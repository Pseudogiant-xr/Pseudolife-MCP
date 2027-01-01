//! Stage 7 of the native installers against a scripted Docker host
//! (issue #2363): PostgreSQL's container moves only after update's checks,
//! the facts probe, a backup and a rollback tag.
use super::*;
use crate::cli::update::postgres::{IMAGE_FACTS, state_answer};
use serde_json::json;
use std::sync::{Arc, Mutex};

const HASH: &str = "1111111111111111aaaa";
const OTHER_HASH: &str = "2222222222222222bbbb";
const IDENTITY_OK: &str = "7300000000000000001";
const PGDATA: &str = "/var/lib/postgresql/18/docker";
const BANK: &str = "pseudolife-mcp_pseudolife_pgdata";
const IMAGE: &str = "pseudolife-pg:18";
const RUNNING_IMAGE: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000001";
const KEPT_IMAGE: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000003";
const ANCHOR: &str = "pseudolife-pg:18-installer-running";
/// What `docker diff` lists for a healthy container (Docker 29, both image
/// stores, 13 December 2026).
const HEALTHY_DIFF: &str = "C /run\nC /run/postgresql\nA /run/postgresql/.s.PGSQL.5432.lock\nA /run/postgresql/.s.PGSQL.5432\n";
const BUILT_IMAGE: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000002";
const BOOKWORM: &str =
    "os=debian\nos_version=12\nlibc=glibc 2.36\nicu=libicuuc.so.72\npg_major=18\npg_version=18.7\n";
const TRIXIE: &str =
    "os=debian\nos_version=13\nlibc=glibc 2.41\nicu=libicuuc.so.76\npg_major=18\npg_version=18.7\n";
const KEEP: &str = " Container pseudolife-mcp-postgres Running \nend of 'compose up' output, interactive run is not supported in dry-run mode\n";
const RECREATE: &str =
    " Container pseudolife-mcp-postgres Recreate \n Container pseudolife-mcp-postgres Recreated \n";

struct World {
    calls: Vec<Vec<String>>,
    /// `None`: no PostgreSQL container on this host.
    container: Option<Value>,
    status: String,
    health: String,
    /// What `config --hash pseudolife-pg` prints now.
    hash: Option<String>,
    dry: (i32, String),
    /// The id the service's tag names.
    tag: String,
    image_facts: String,
    daemon: bool,
    /// The recreated container comes up healthy.
    comes_healthy: bool,
    /// What happened, in order, beyond reads: `build`, `start`, `backup`,
    /// `rollback-tag`, `recreate`, `restore`, `others`, `whole`, `put-back`.
    events: Vec<String>,
    generation: u32,
    project: String,
    /// The containerd store dropped the image the container was created
    /// from (an earlier build moved its tag).
    dropped: bool,
    /// The container a `docker commit` copy was kept from.
    committed: Option<String>,
    /// What `docker diff` lists for the container's writable layer.
    diff: String,
    /// One fault the host injects (see `answer`), "" for none.
    fault: &'static str,
    /// A PostgreSQL container of this stack under another name.
    renamed: Option<String>,
    /// `compose pull` ran.
    pulled: bool,
}

#[derive(Clone)]
struct Host(Arc<Mutex<World>>);

fn container(id: &str, image: &str) -> Value {
    json!({
        "Id": id,
        "Image": image,
        "Config": {
            "Labels": {
                "com.docker.compose.project": "pseudolife-mcp",
                "com.docker.compose.service": PG_SERVICE,
                "com.docker.compose.config-hash": HASH,
            },
            "Env": [format!("PGDATA={PGDATA}"), "PG_MAJOR=18"],
        },
        "State": {"Running": true},
        "Mounts": [{"Type": "volume", "Name": BANK, "Destination": "/var/lib/postgresql"}],
    })
}

/// The rendered stack, with `fault` changing PostgreSQL's definition.
fn config_with(fault: &str) -> Value {
    let mut config = json!({
        "services": {
            PG_SERVICE: {
                "build": {"context": "ops", "dockerfile": "Dockerfile.pg"},
                "image": IMAGE,
                "container_name": PG_CONTAINER,
                "user": "999:999",
                "environment": {"POSTGRES_USER": "pseudolife", "POSTGRES_DB": "pseudolife_memory"},
                "volumes": [{"type": "volume", "source": "pseudolife_pgdata", "target": "/var/lib/postgresql"}],
            },
            "pseudolife-daemon": {"image": "pseudolife-daemon:local", "container_name": DAEMON_CONTAINER},
            "pseudolife-extractor": {"image": "extractor", "profiles": ["disabled"]},
        },
        "volumes": {"pseudolife_pgdata": {"name": BANK}},
    });
    let pg = &mut config["services"][PG_SERVICE];
    match fault {
        "no-image" => pg["image"] = json!(""),
        "release-image" => pg["image"] = json!("ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.35.0"),
        "nested" => pg["volumes"].as_array_mut().unwrap().push(
            json!({"type": "bind", "source": "/srv/other", "target": "/var/lib/postgresql/18"}),
        ),
        "pgdata-def" => pg["environment"]["PGDATA"] = json!("/var/lib/postgresql/elsewhere"),
        "renamed-config" => pg["container_name"] = json!("my-pg"),
        _ => {}
    }
    config
}

impl Host {
    fn new() -> Self {
        Host(Arc::new(Mutex::new(World {
            calls: vec![],
            container: Some(container("old", RUNNING_IMAGE)),
            status: "running".into(),
            health: "healthy".into(),
            hash: Some(HASH.into()),
            dry: (0, KEEP.into()),
            tag: RUNNING_IMAGE.into(),
            image_facts: BOOKWORM.into(),
            daemon: true,
            comes_healthy: true,
            events: vec![],
            generation: 0,
            project: "pseudolife-mcp".into(),
            dropped: false,
            committed: None,
            diff: HEALTHY_DIFF.into(),
            fault: "",
            renamed: None,
            pulled: false,
        })))
    }

    fn set(&self, f: impl FnOnce(&mut World)) -> &Self {
        f(&mut self.0.lock().unwrap());
        self
    }

    fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().events.clone()
    }

    fn tag(&self) -> String {
        self.0.lock().unwrap().tag.clone()
    }

    fn container_id(&self) -> Option<String> {
        let w = self.0.lock().unwrap();
        w.container
            .as_ref()
            .map(|c| c["Id"].as_str().unwrap().to_owned())
    }

    fn compose_calls(&self, word: &str) -> Vec<Vec<String>> {
        self.0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c[0] == "compose" && c.iter().any(|a| a == word))
            .cloned()
            .collect()
    }

    fn answer(&self, args: &[String]) -> (i32, String) {
        let mut w = self.0.lock().unwrap();
        w.calls.push(args.to_vec());
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        // What follows `up` in a Compose call.
        let after: Vec<&str> = a
            .iter()
            .position(|x| *x == "up")
            .map_or(vec![], |i| a[i + 1..].to_vec());
        let image_of = |w: &World| {
            w.container
                .as_ref()
                .map(|c| c["Image"].as_str().unwrap().to_owned())
                .unwrap_or_default()
        };
        let pre = |t: &str| t.starts_with("pseudolife-pg:18-pre-install-");
        let restore = a.iter().any(|f| f.contains("rollback-pg"));
        match (w.fault, a.as_slice()) {
            ("stat-fails", ["exec", PG_CONTAINER, "stat", ..]) => return (1, "Error".into()),
            ("owner-differs", ["exec", PG_CONTAINER, "stat", ..]) => return (0, "0".into()),
            ("identity", ["exec", PG_CONTAINER, "sh", "-c", _, "sh", _]) => {
                return (1, String::new());
            }
            ("image-pgdata", ["image", "inspect", "-f", "{{json .Config.Env}}", IMAGE]) => {
                return (0, json!(["PGDATA=/var/lib/postgresql/data"]).to_string());
            }
            ("rollback-exists", ["image", "inspect", "-f", "{{.Id}}", t]) if pre(t) => {
                return (0, "sha256:ffff".into());
            }
            ("tag-fails", ["tag", _, t]) if pre(t) => return (1, "Error".into()),
            ("restore-fails", ["compose", ..]) if restore && after.first() == Some(&"-d") => {
                return (1, "restore failed".into());
            }
            _ => {}
        }
        match (w.fault, a.as_slice()) {
            ("inspect-fails", ["inspect", PG_CONTAINER]) => {
                return (1, "Cannot connect to the Docker daemon".into());
            }
            ("inspect-finds-no-socket", ["inspect", PG_CONTAINER]) => {
                return (
                    1,
                    "[]\nfailed to connect to the docker API at unix:///var/run/docker.sock: connect: no such file or directory".into(),
                );
            }
            ("ps-fails", ["ps", ..]) => return (1, "Error".into()),
            ("image-unreadable", ["image", "inspect", "-f", "{{.Id}}", IMAGE]) => {
                return (1, "Error: context deadline exceeded".into());
            }
            ("inspect-after-recreate-fails", ["inspect", PG_CONTAINER])
                if w.events.last().is_some_and(|e| e == "recreate") =>
            {
                return (1, "Error: context deadline exceeded".into());
            }
            ("unpause-fails", ["unpause", _]) => return (1, "Error".into()),
            ("image-missing", ["image", "inspect", "-f", "{{.Id}}", IMAGE]) if !w.pulled => {
                return (1, "Error: No such image".into());
            }
            _ => {}
        }
        match a.as_slice() {
            ["diff", _] => (0, w.diff.clone()),
            ["ps", "-a", ..] => {
                assert!(
                    a.contains(&"label=com.docker.compose.oneoff=False"),
                    "{a:?}"
                );
                (0, w.renamed.clone().unwrap_or_default())
            }
            ["exec", PG_CONTAINER, "pg_isready", "-q"] => {
                w.events.push("pg_isready".into());
                if w.fault == "recovering" {
                    // Accepts connections from the third question on.
                    w.generation += 1;
                    return (i32::from(w.generation < 3), String::new());
                }
                (
                    if w.fault == "accepts" || w.fault == "healthy-later" {
                        0
                    } else {
                        1
                    },
                    String::new(),
                )
            }
            ["pause", _] => {
                w.events.push("pause".into());
                match w.fault {
                    // It took effect but reported a failure (a timeout).
                    "pause-fails" => (1, String::new()),
                    // Another installer run holds it paused for its own copy.
                    "pause-refused" => (1, "Error response: container is already paused".into()),
                    _ => (0, String::new()),
                }
            }
            ["unpause", _] => {
                w.events.push("unpause".into());
                (0, String::new())
            }
            ["compose", .., "config", "--services"] if w.fault == "services-fails" => {
                (1, "Error".into())
            }
            ["compose", .., "config", "--services"] => {
                (0, format!("pseudolife-daemon\n{PG_SERVICE}\n"))
            }
            ["compose", .., "pull", PG_SERVICE] => {
                w.events.push("pull".into());
                w.pulled = true;
                (0, String::new())
            }
            ["compose", ..] if after.starts_with(&["--no-start", "--no-build", "--no-deps"]) => {
                assert_eq!(after[3..], ["pseudolife-daemon"]);
                w.events.push("create-daemon".into());
                w.daemon = true;
                (0, String::new())
            }
            ["tag", _, to] if to.ends_with("-installer-running") && *to != ANCHOR => {
                (0, String::new())
            }
            ["inspect", PG_CONTAINER] => match &w.container {
                Some(c) => {
                    let mut c = c.clone();
                    c["Config"]["Labels"]["com.docker.compose.project"] = json!(w.project);
                    (0, json!([c]).to_string())
                }
                None => (1, format!("[]\nError: No such object: {PG_CONTAINER}")),
            },
            ["inspect", "-f", format, PG_CONTAINER] if format.contains("State.Status") => {
                if w.fault == "state-unreadable" {
                    return (1, String::new());
                }
                if w.fault == "state-cut-short" {
                    return (0, "0123abcd|running|{\"Status\":\"runn".into());
                }
                if w.fault == "state-unreadable-briefly" && w.generation < 4 {
                    // Docker answers again after four failed reads.
                    w.generation += 1;
                    return (1, String::new());
                }
                if w.fault == "healthy-later" {
                    // Docker's probe passes after a few polls.
                    w.generation += 1;
                    if w.generation > 2 {
                        w.health = "healthy".into();
                    }
                }
                match &w.container {
                    Some(c) => {
                        state_answer(format, c["Id"].as_str().unwrap(), &w.status, &w.health)
                    }
                    None => (1, String::new()),
                }
            }
            ["inspect", "-f", "{{.Id}}|{{.Image}}", PG_CONTAINER] => match &w.container {
                _ if w.fault == "put-back-unreadable" => (1, "Error: daemon busy".into()),
                Some(c) => (0, format!("{}|{}", c["Id"].as_str().unwrap(), image_of(&w))),
                None => (1, String::new()),
            },
            ["image", "inspect", "-f", "{{.Id}}", id] if *id == image_of(&w) && !w.dropped => {
                (0, (*id).to_owned())
            }
            ["image", "inspect", "-f", format, ANCHOR] if format.contains(ANCHOR_LABEL) => {
                match &w.committed {
                    Some(owner) => (0, format!("{owner}|{KEPT_IMAGE}")),
                    None => (1, "Error: No such image".into()),
                }
            }
            ["image", "inspect", "-f", "{{.Id}}", ANCHOR] if w.committed.is_some() => {
                (0, KEPT_IMAGE.into())
            }
            [
                "commit",
                "--pause=false",
                "--change",
                change,
                "--change",
                "ENV POSTGRES_PASSWORD=",
                id,
                to,
            ] if to.starts_with(ANCHOR) => {
                // Every copy is made of a paused container.
                assert_eq!(w.events.last().map(String::as_str), Some("pause"));
                assert_eq!(*change, format!("LABEL {ANCHOR_LABEL}={id}"));
                w.events.push("commit".into());
                w.committed = Some((*id).to_owned());
                (0, String::new())
            }
            ["tag", from, ANCHOR] => {
                assert_eq!(*from, image_of(&w));
                (0, String::new())
            }
            ["inspect", "-f", "{{json .Config.Env}}", PG_CONTAINER] => {
                (0, json!([format!("PGDATA={PGDATA}")]).to_string())
            }
            ["ps", "-aq", "--filter", filter] if *filter == "name=^pseudolife-mcp-daemon$" => {
                match (w.fault, w.daemon) {
                    ("daemon-list-fails", _) => (1, "Cannot connect to the Docker daemon".into()),
                    (_, true) => (0, "daemon-id\n".into()),
                    (_, false) => (0, String::new()),
                }
            }
            ["inspect", "-f", "{{.Id}}", DAEMON_CONTAINER] | ["inspect", DAEMON_CONTAINER] => {
                if w.daemon {
                    (0, json!([{"Id": "daemon-id"}]).to_string())
                } else {
                    (1, "Error: No such object".into())
                }
            }
            ["stop", "--time", "120", id] => {
                assert_eq!(
                    Some(*id),
                    w.container.as_ref().and_then(|c| c["Id"].as_str())
                );
                w.events.push("stop".into());
                w.status = "exited".into();
                (0, String::new())
            }
            ["start", id] => {
                assert_eq!(
                    Some(*id),
                    w.container.as_ref().and_then(|c| c["Id"].as_str())
                );
                w.events.push("start".into());
                w.status = "running".into();
                w.health = "healthy".into();
                (0, String::new())
            }
            ["exec", PG_CONTAINER, "stat", ..] => (0, "999".into()),
            ["exec", PG_CONTAINER, "sh", "-c", script] if *script == IMAGE_FACTS => {
                (0, BOOKWORM.into())
            }
            ["exec", PG_CONTAINER, "sh", "-c", _, "sh", dir] if *dir == PGDATA => {
                (0, IDENTITY_OK.into())
            }
            ["run", "--rm", "--pull", "never", .., image, "-c", script]
                if *script == IMAGE_FACTS && *image == IMAGE =>
            {
                if w.fault == "unreadable-after-probe" {
                    w.fault = "image-unreadable";
                }
                (0, w.image_facts.clone())
            }
            ["image", "inspect", "-f", "{{json .Config.Env}}", IMAGE] => {
                (0, json!([format!("PGDATA={PGDATA}")]).to_string())
            }
            ["image", "inspect", "-f", "{{.Id}}", IMAGE] => {
                let id = w.tag.clone();
                if w.fault == "move-on-next-inspect" {
                    // Another build moves the tag once the probe has read it.
                    w.fault = "";
                    w.tag = "sha256:moved".into();
                }
                (0, id)
            }
            ["image", "inspect", "-f", "{{.Id}}", _] => (1, "Error: No such image".into()),
            ["tag", from, to] => {
                if *to == IMAGE {
                    w.events.push("put-back".into());
                    w.tag = (*from).to_owned();
                } else {
                    assert!(to.starts_with("pseudolife-pg:18-pre-install-"), "{to}");
                    let kept = if w.committed.is_some() {
                        KEPT_IMAGE
                    } else {
                        RUNNING_IMAGE
                    };
                    assert_eq!(*from, kept);
                    w.events.push("rollback-tag".into());
                }
                (0, String::new())
            }
            ["compose", .., "config", "--format", "json"] => (0, config_with(w.fault).to_string()),
            ["compose", .., "config", "--hash", PG_SERVICE] => match &w.hash {
                Some(hash) => (0, format!("{PG_SERVICE} {hash}\n")),
                None => (1, "secret-bearing compose error".into()),
            },
            [
                "compose",
                "--progress",
                "plain",
                ..,
                "up",
                "--dry-run",
                "--no-build",
                "--no-deps",
                PG_SERVICE,
            ] => w.dry.clone(),
            ["compose", .., "build"] if w.fault == "build-fails" => (1, "build failed".into()),
            ["compose", .., "build"] => {
                if w.fault == "moves-after-probe" {
                    w.fault = "move-on-next-inspect";
                }
                w.events.push("build".into());
                w.tag = BUILT_IMAGE.into();
                (0, String::new())
            }
            ["compose", .., "up", "-d", build] if *build == "--build" || *build == "--no-build" => {
                w.events.push("whole".into());
                (0, String::new())
            }
            ["compose", ..]
                if after.starts_with(&["-d", "--no-build", "--no-deps"])
                    && !after.contains(&PG_SERVICE) =>
            {
                assert_eq!(after[3..], ["pseudolife-daemon"]);
                w.events.push("others".into());
                w.daemon = true;
                if w.fault == "others-fails" {
                    return (1, "the extractor failed to start".into());
                }
                if w.fault == "others-replaces" {
                    w.container.as_mut().unwrap()["Id"] = json!("replaced");
                }
                (0, String::new())
            }
            ["compose", ..]
                if after.starts_with(&["-d", "--no-deps", "--no-build", "--timeout", "120"])
                    && after.last() == Some(&PG_SERVICE) =>
            {
                let rest = &after[5..];
                w.generation += 1;
                let kept = if w.committed.is_some() {
                    KEPT_IMAGE
                } else {
                    RUNNING_IMAGE
                };
                let image = if restore {
                    kept.to_owned()
                } else if w.fault == "recreate-other-image" {
                    "sha256:other".to_owned()
                } else {
                    w.tag.clone()
                };
                w.events
                    .push(if restore { "restore" } else { "recreate" }.into());
                assert!(rest.contains(&"--force-recreate"), "{rest:?}");
                w.container = Some(container(&format!("new-{}", w.generation), &image));
                w.health = if restore || w.comes_healthy {
                    "healthy"
                } else {
                    "unhealthy"
                }
                .into();
                (0, String::new())
            }
            _ => (1, format!("unscripted: {a:?}")),
        }
    }
}

struct Run {
    host: Host,
    data: PathBuf,
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
        let _ = std::fs::remove_file(&self.data);
    }
}

impl Run {
    fn new() -> Self {
        Run {
            host: Host::new(),
            data: crate::cli::update::seams::temp_root()
                .join(format!("pl-installer-pg-{}", uuid::Uuid::new_v4().simple())),
        }
    }

    /// One installer stage 7; `backup_fails` stands in for a failed backup.
    fn stage(&self, build: bool, backup_fails: bool) -> (Update, Result<()>) {
        let mut u = Update::new(Options {
            rollback_suffix: "pre-install-20261213-120000".into(),
            ..Options::default()
        });
        u.rerun_hint = Some(RERUN);
        u.o.as_json = true;
        u.o.health_retries = 2;
        u.o.health_delay_ms = 0;
        u.data_override = Some(self.data.clone());
        let host = self.host.clone();
        u.command_script = Some(Box::new(move |args: &[String]| host.answer(args)));
        u.health_probe = Some(|| Some(json!({"status": "ok"})));
        if self.host.0.lock().unwrap().fault == "overlay" {
            // The rollback overlay's directory cannot be made: a file is in
            // the way.
            std::fs::create_dir_all(self.data.parent().unwrap()).unwrap();
            std::fs::write(&self.data, "not a directory").unwrap();
        }
        let host = self.host.clone();
        let stage = Stage {
            compose: vec!["-p".into(), "pseudolife-mcp".into()],
            env: Environment::new(),
            build,
            repo: PathBuf::from("checkout"),
            backup: Some(Box::new(move |u: &mut Update| {
                let mut w = host.0.lock().unwrap();
                w.events.push("backup".into());
                if w.fault == "backup-script-missing" {
                    // update's own checkout backup, in a checkout without one.
                    drop(w);
                    let repo = std::path::Path::new("no-such-checkout");
                    return u
                        .project_backup(repo, PG_CONTAINER, DAEMON_CONTAINER, "u", "d")
                        .map(|_| ());
                }
                // What can change while the backup runs.
                match w.fault {
                    "container-changed" => {
                        w.container.as_mut().unwrap()["Id"] = json!("swapped");
                    }
                    "hash-changed" => w.hash = Some(OTHER_HASH.into()),
                    // Another build moves PostgreSQL's tag while the backup runs.
                    "moves-during-backup" => w.tag = "sha256:moved".into(),
                    "unreadable-after-backup" => w.fault = "image-unreadable",
                    _ => {}
                }
                if backup_fails {
                    Err(UpdateError::new(
                        "the backup failed; fix the backup error; nothing was deployed",
                    ))
                } else {
                    Ok(())
                }
            })),
            expired: false,
        };
        let result = stage.run(&mut u);
        (u, result)
    }
}

#[test]
fn dry_run_keeps_only_a_running_line() {
    assert!(dry_run_keeps(0, KEEP));
    assert!(!dry_run_keeps(0, RECREATE));
    // A stopped container prints no line; an error, nothing to read.
    assert!(!dry_run_keeps(0, "end of 'compose up' output\n"));
    assert!(!dry_run_keeps(1, KEEP));
    assert!(!dry_run_keeps(0, ""));
    // Another container's line says nothing about PostgreSQL's.
    assert!(!dry_run_keeps(
        0,
        " Container pseudolife-mcp-daemon Running \n"
    ));
    assert!(!dry_run_keeps(
        0,
        " Container pseudolife-mcp-postgres Running \n Container pseudolife-mcp-postgres Recreate \n"
    ));
}

#[test]
fn a_fresh_install_brings_the_whole_stack_up_as_before() {
    for build in [true, false] {
        let run = Run::new();
        run.host.set(|w| w.container = None);
        let (_, result) = run.stage(build, false);
        result.unwrap();
        assert_eq!(run.host.events(), ["whole"]);
        let ups = run.host.compose_calls("up");
        assert_eq!(ups.len(), 1);
        let tail: Vec<&str> = ups[0]
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(String::as_str)
            .collect();
        assert_eq!(
            tail,
            ["up", "-d", if build { "--build" } else { "--no-build" }]
        );
    }
}

#[test]
fn a_stack_with_no_postgres_service_brings_the_whole_stack_up() {
    let run = Run::new();
    let mut u = Update::new(Options::default());
    let host = run.host.clone();
    u.command_script = Some(Box::new(move |args: &[String]| {
        if args.iter().any(|a| a == "json") && args.iter().any(|a| a == "config") {
            return (
                0,
                json!({"services": {"pseudolife-daemon": {}}}).to_string(),
            );
        }
        host.answer(args)
    }));
    let stage = Stage {
        compose: vec![],
        env: Environment::new(),
        build: false,
        repo: PathBuf::new(),
        backup: None,
        expired: false,
    };
    stage.run(&mut u).unwrap();
    assert_eq!(run.host.events(), ["whole"]);
}

#[test]
fn an_unchanged_rerun_takes_no_backup_and_leaves_postgres_out_of_up() {
    for build in [true, false] {
        let run = Run::new();
        let (_, result) = run.stage(build, false);
        result.unwrap();
        let expected: &[&str] = if build {
            &["build", "others"]
        } else {
            &["others"]
        };
        assert_eq!(run.host.events(), expected);
        assert_eq!(run.host.container_id().as_deref(), Some("old"));
    }
}

#[test]
fn a_rebuilt_image_moves_postgres_only_after_probe_backup_and_rollback_tag() {
    // W230's stale base: the build gives PostgreSQL a new image, and Compose
    // would recreate the container on it.
    let run = Run::new();
    run.host.set(|w| w.dry = (0, RECREATE.into()));
    let (u, result) = run.stage(true, false);
    result.unwrap();
    assert_eq!(
        run.host.events(),
        ["build", "backup", "rollback-tag", "recreate", "others"]
    );
    let calls = run.host.0.lock().unwrap().calls.clone();
    let probe = calls
        .iter()
        .position(|c| c[0] == "run" && c.iter().any(|a| *a == IMAGE_FACTS))
        .expect("the facts probe ran");
    let recreate = calls
        .iter()
        .position(|c| c[0] == "compose" && c.iter().any(|a| a == "--timeout"))
        .unwrap();
    assert!(probe < recreate);
    assert_eq!(run.host.container_id().as_deref(), Some("new-1"));
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s
                .contains("PostgreSQL's container would be replaced (Compose would recreate it)")),
        "{:?}",
        u.report.steps
    );
}

#[test]
fn a_changed_definition_or_an_unreadable_answer_takes_the_same_steps() {
    for (name, setup) in [
        (
            "definition",
            Box::new(|w: &mut World| w.hash = Some(OTHER_HASH.into())) as Box<dyn Fn(&mut World)>,
        ),
        (
            "dry run failed",
            Box::new(|w: &mut World| w.dry = (1, "unknown flag: --dry-run".into())),
        ),
        (
            "no line",
            Box::new(|w: &mut World| w.dry = (0, String::new())),
        ),
    ] {
        let run = Run::new();
        run.host.set(|w| setup(w));
        let (_, result) = run.stage(false, false);
        result.unwrap_or_else(|e| panic!("{name}: {}", e.message));
        assert_eq!(
            run.host.events(),
            ["backup", "rollback-tag", "recreate", "others"],
            "{name}"
        );
    }
}

#[test]
fn different_facts_refuse_the_whole_stage_and_point_the_tag_back() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.image_facts = TRIXIE.into();
    });
    for attempt in 0..2 {
        // No success record is saved, so the next rerun checks again and
        // refuses the same way.
        let (_, result) = run.stage(true, false);
        let message = result.unwrap_err().message;
        assert!(message.contains("issue #2225"), "{message}");
        assert!(
            message.contains("PostgreSQL and the daemon were left as they were"),
            "{message}"
        );
        assert!(message.contains("rerun the installer"), "{message}");
        assert!(!message.contains("pseudolife-mcp update"), "{message}");
        assert_eq!(
            run.host.container_id().as_deref(),
            Some("old"),
            "attempt {attempt}"
        );
        assert_eq!(run.host.tag(), RUNNING_IMAGE, "attempt {attempt}");
    }
    assert_eq!(
        run.host.events(),
        ["build", "put-back", "build", "put-back"]
    );
}

#[test]
fn a_failed_backup_leaves_postgres_and_the_daemon_as_they_were() {
    let run = Run::new();
    run.host.set(|w| w.dry = (0, RECREATE.into()));
    for _ in 0..2 {
        let (_, result) = run.stage(true, true);
        let message = result.unwrap_err().message;
        assert!(message.contains("the backup failed"), "{message}");
        assert_eq!(run.host.container_id().as_deref(), Some("old"));
        assert_eq!(run.host.tag(), RUNNING_IMAGE);
    }
    assert_eq!(
        run.host.events(),
        ["build", "backup", "put-back", "build", "backup", "put-back"]
    );
}

#[test]
fn a_daemon_listing_that_fails_is_refused_not_taken_for_missing() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "daemon-list-fails";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.starts_with("Docker could not list the daemon's container"),
        "{message}"
    );
    // Nothing created, backed up or moved; the tag is pointed back.
    assert_eq!(run.host.events(), ["build", "put-back"]);
    assert_eq!(run.host.container_id().as_deref(), Some("old"));
}

#[test]
fn a_missing_daemon_is_created_not_started_before_the_backup() {
    // Nothing runs on the bank before the backup: the daemon's container
    // exists for the backup to check, and starts only after PostgreSQL moved.
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.daemon = false;
    });
    let (_, result) = run.stage(true, false);
    result.unwrap();
    assert_eq!(
        run.host.events(),
        [
            "build",
            "create-daemon",
            "backup",
            "rollback-tag",
            "recreate",
            "others"
        ]
    );
    // A failed backup leaves it created and stopped, and PostgreSQL as it was.
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.daemon = false;
    });
    let (_, result) = run.stage(true, true);
    assert!(result.unwrap_err().message.contains("rerun the installer"));
    assert_eq!(
        run.host.events(),
        ["build", "create-daemon", "backup", "put-back"]
    );
    assert_eq!(run.host.container_id().as_deref(), Some("old"));
}

#[test]
fn a_stopped_container_is_started_not_replaced() {
    let run = Run::new();
    run.host.set(|w| {
        w.status = "exited".into();
        w.health = String::new();
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(run.host.events(), ["start", "others"]);
    assert_eq!(run.host.container_id().as_deref(), Some("old"));
}

#[test]
fn a_failed_recreate_restores_the_previous_image_and_starts_nothing_else() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.comes_healthy = false;
    });
    let (u, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("; PostgreSQL on its previous image is running again and healthy, and the daemon was not changed."),
        "{message}"
    );
    assert!(message.contains("rerunning the installer"), "{message}");
    // The restore runs the current compose files with the previous image, so
    // no line says the previous container comes back.
    let steps = u.report.steps.join("\n");
    for words in [
        "; to bring the previous image back: ",
        "; restoring PostgreSQL on its previous image (docker logs",
        "PostgreSQL on its previous image is running again and healthy (same cluster)",
    ] {
        assert!(steps.contains(words), "{words}: {steps}");
    }
    assert!(
        !format!("{message}{steps}").contains("previous container"),
        "{message}{steps}"
    );
    assert_eq!(
        run.host.events(),
        [
            "build",
            "backup",
            "rollback-tag",
            "recreate",
            "restore",
            "put-back"
        ]
    );
    assert_eq!(run.host.tag(), RUNNING_IMAGE);
}

#[test]
fn another_projects_container_is_refused_before_anything_runs() {
    let run = Run::new();
    run.host.set(|w| w.project = "someone-else".into());
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("someone-else"), "{message}");
    assert!(run.host.events().is_empty());
}

#[test]
fn an_image_the_containerd_store_dropped_is_kept_from_its_container_once() {
    // An earlier build moved the tag and the containerd store dropped the
    // image the container was created from: the rollback tag is made from a
    // copy of the container, kept once and reused by the next run.
    let run = Run::new();
    run.host.set(|w| {
        w.dropped = true;
        w.dry = (0, RECREATE.into());
        w.image_facts = TRIXIE.into();
    });
    let (_, result) = run.stage(true, false);
    assert!(result.unwrap_err().message.contains("issue #2225"));
    // The refusal points the service tag at the kept copy.
    assert_eq!(run.host.tag(), KEPT_IMAGE);
    run.host.set(|w| w.image_facts = BOOKWORM.into());
    let (u, result) = run.stage(true, false);
    result.unwrap();
    // The first run made the copy; this one reuses it.
    assert_eq!(u.cleanup_scopes, 0);
    assert_eq!(
        run.host.events(),
        [
            "pause",
            "commit",
            "unpause",
            "build",
            "put-back",
            "build",
            "backup",
            "rollback-tag",
            "recreate",
            "others"
        ]
    );
}

#[test]
fn the_images_of_all_releases_are_kept_under_one_name() {
    // Issue #2226: one name per release would keep every release's image.
    let run = Run::new();
    run.host.set(|w| w.fault = "release-image");
    let (_, result) = run.stage(true, false);
    result.unwrap();
    let calls = run.host.0.lock().unwrap().calls.clone();
    let kept: Vec<_> = calls
        .iter()
        .filter(|c| c[0] == "tag" && c[2].ends_with("-installer-running"))
        .collect();
    assert_eq!(kept, [&["tag", RUNNING_IMAGE, ANCHOR]]);
    for (image, name) in [
        (IMAGE, IMAGE),
        ("ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.35.0", IMAGE),
        ("ghcr.io/pseudogiant-xr/pseudolife-pg:18", IMAGE),
        ("my-postgres:18", "my-postgres:18"),
    ] {
        assert_eq!(anchored(image), name);
    }
}

#[test]
fn a_kept_image_is_refused_when_docker_cannot_keep_it() {
    let run = Run::new();
    run.host.set(|w| w.dropped = true);
    let mut u = Update::new(Options::default());
    let host = run.host.clone();
    u.command_script = Some(Box::new(move |args: &[String]| {
        if args[0] == "commit" {
            return (1, "no space left on device".into());
        }
        host.answer(args)
    }));
    let stage = Stage {
        compose: vec![],
        env: Environment::new(),
        build: true,
        repo: PathBuf::new(),
        backup: None,
        expired: false,
    };
    let message = stage.run(&mut u).unwrap_err().message;
    assert!(
        message.contains("could not keep the image PostgreSQL runs"),
        "{message}"
    );
    // Refused before the build: nothing changed, and PostgreSQL runs again.
    assert_eq!(run.host.events(), ["pause", "unpause"]);
}

#[test]
fn only_postgres_runtime_files_count_as_no_bank_data() {
    for line in HEALTHY_DIFF.lines().chain([
        "C /var/run",
        "C /var/run/postgresql",
        "A /var/run/postgresql/.s.PGSQL.5432",
        "D /etc/motd",
        "",
    ]) {
        assert!(runtime_only(line), "{line:?}");
    }
    for line in [
        // A data directory off its volume, a dump left behind, anything new.
        "C /var/lib/postgresql",
        "A /var/lib/postgresql/18/docker/base/16384/2619",
        "A /tmp/pl_backup-20261213-120000.sql.gz",
        "A /run/postgresql/dump.sql",
        "A /run/postgresql/sub/.s.PGSQL.5432",
        "C /tmp",
        "A /run",
        "X /run",
        "garbage",
    ] {
        assert!(!runtime_only(line), "{line:?}");
    }
}

#[test]
fn a_container_holding_anything_else_is_never_copied() {
    for (name, diff, code) in [
        (
            "dump",
            format!("{HEALTHY_DIFF}A /tmp/pl_backup-20261213-120000.sql.gz\n"),
            0,
        ),
        (
            "data off its volume",
            "C /var/lib/postgresql\nA /var/lib/postgresql/18/docker/PG_VERSION\n".to_owned(),
            0,
        ),
        ("unreadable", String::new(), 1),
    ] {
        let run = Run::new();
        run.host.set(|w| {
            w.dropped = true;
            w.dry = (0, RECREATE.into());
            w.diff = diff.clone();
        });
        if code != 0 {
            run.host.set(|w| w.fault = "diff-fails");
        }
        let mut u = Update::new(Options::default());
        u.rerun_hint = Some(RERUN);
        let host = run.host.clone();
        u.command_script = Some(Box::new(move |args: &[String]| {
            if args[0] == "diff" && host.0.lock().unwrap().fault == "diff-fails" {
                return (1, "Error".into());
            }
            host.answer(args)
        }));
        let stage = Stage {
            compose: vec![],
            env: Environment::new(),
            build: true,
            repo: PathBuf::new(),
            backup: None,
            expired: false,
        };
        let message = stage.run(&mut u).unwrap_err().message;
        assert!(
            message.contains("could be bank data, so it made no copy"),
            "{name}: {message}"
        );
        assert!(message.contains("rerun the installer"), "{name}: {message}");
        if code == 0 {
            assert_eq!(run.host.events(), ["pause", "unpause"], "{name}");
        }
        assert!(run.host.0.lock().unwrap().committed.is_none(), "{name}");
    }
}

#[test]
fn every_shared_refusal_names_the_installer_and_moves_nothing() {
    // Each refusal update's own code can give on the installer's path.
    for fault in [
        "no-image",
        "nested",
        "pgdata-def",
        "pgdata-missing",
        "mounts",
        "stat-fails",
        "owner-differs",
        "identity",
        "image-pgdata",
        "facts",
        "facts-unread",
        "facts-partial",
        "backup-script-missing",
        "rollback-exists",
        "tag-fails",
        "overlay",
        "container-changed",
        "hash-changed",
        "restore-fails",
    ] {
        let run = Run::new();
        run.host.set(|w| {
            w.dry = (0, RECREATE.into());
            w.fault = fault;
            let c = w.container.as_mut().unwrap();
            match fault {
                "facts" => w.image_facts = TRIXIE.into(),
                // The image's probe printed nothing, or no ICU library.
                "facts-unread" => w.image_facts = String::new(),
                "facts-partial" => w.image_facts = BOOKWORM.replace("icu=libicuuc.so.72\n", ""),
                "restore-fails" => w.comes_healthy = false,
                "pgdata-missing" => c["Config"]["Env"] = json!(["PG_MAJOR=18"]),
                "mounts" => c["Mounts"][0]["Name"] = json!("another-volume"),
                _ => {}
            }
        });
        let (_, result) = run.stage(true, false);
        let message = result
            .err()
            .unwrap_or_else(|| panic!("{fault}: no refusal"))
            .message;
        let arm = match fault {
            "facts-unread" => "the installer could not read the OS release",
            "facts-partial" => "does not report its ICU library; the installer moves",
            "backup-script-missing" => "the checkout backup script is missing",
            _ => "",
        };
        assert!(message.contains(arm), "{fault}: {message}");
        for update_only in [
            "pseudolife-mcp update",
            "--no-backup",
            "--rollback-tag",
            "--force-rollback-tag",
        ] {
            assert!(!message.contains(update_only), "{fault}: {message}");
        }
        assert!(
            message.contains("rerun the installer") || message.contains("rerunning the installer"),
            "{fault}: {message}"
        );
        let events = run.host.events();
        assert!(
            !events.contains(&"others".to_owned()),
            "{fault}: {events:?}"
        );
        if fault != "restore-fails" {
            assert!(
                !events.contains(&"recreate".to_owned()),
                "{fault}: {events:?}"
            );
        }
    }
}

fn bare_stage(run: &Run) -> (Update, Stage) {
    let mut u = Update::new(Options::default());
    u.rerun_hint = Some(RERUN);
    u.o.health_retries = 2;
    u.o.health_delay_ms = 0;
    u.data_override = Some(run.data.clone());
    let host = run.host.clone();
    u.command_script = Some(Box::new(move |args: &[String]| host.answer(args)));
    u.health_probe = Some(|| Some(json!({"status": "ok"})));
    let stage = Stage {
        compose: vec![],
        env: Environment::new(),
        build: true,
        repo: PathBuf::new(),
        backup: Some(Box::new(|_u: &mut Update| Ok(()))),
        expired: false,
    };
    (u, stage)
}

#[test]
fn a_postgres_container_under_another_name_is_refused_not_replaced() {
    // Compose finds the service's container by its labels: the whole
    // stack's `up` would replace one under another name with no backup.
    for (case, set) in [
        (
            "renamed container",
            Box::new(|w: &mut World| {
                w.container = None;
                w.renamed = Some("my-pg".into());
            }) as Box<dyn Fn(&mut World)>,
        ),
        (
            "renamed in the definition",
            Box::new(|w: &mut World| w.fault = "renamed-config"),
        ),
        (
            "docker ps fails",
            Box::new(|w: &mut World| {
                w.container = None;
                w.fault = "ps-fails";
            }),
        ),
        (
            "docker inspect fails",
            Box::new(|w: &mut World| w.fault = "inspect-fails"),
        ),
        (
            "docker has no socket",
            Box::new(|w: &mut World| w.fault = "inspect-finds-no-socket"),
        ),
    ] {
        let run = Run::new();
        run.host.set(|w| set(w));
        let (mut u, stage) = bare_stage(&run);
        let message = stage.run(&mut u).unwrap_err().message;
        assert!(message.contains("rerun the installer"), "{case}: {message}");
        assert!(
            run.host.events().is_empty(),
            "{case}: {:?}",
            run.host.events()
        );
    }
}

#[test]
fn a_tag_moved_after_the_probe_is_refused_before_the_backup() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "moves-after-probe";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("now names another image"), "{message}");
    assert_eq!(run.host.events(), ["build", "put-back"]);
}

#[test]
fn a_tag_that_cannot_be_pointed_back_is_named() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.image_facts = TRIXIE.into();
        w.fault = "put-back-unreadable";
    });
    let (u, result) = run.stage(true, false);
    assert!(result.unwrap_err().message.contains("issue #2225"));
    assert!(
        u.report.steps.iter().any(|s| s.starts_with(
            "WARNING: could not read the image PostgreSQL runs, so pseudolife-pg:18 may still name"
        )),
        "{:?}",
        u.report.steps
    );
    assert!(!run.host.events().contains(&"put-back".to_owned()));
}

#[test]
fn an_image_read_that_fails_before_or_after_the_backup_refuses_and_pulls_nothing() {
    for (fault, backup) in [
        ("unreadable-after-probe", false),
        ("unreadable-after-backup", true),
    ] {
        let run = Run::new();
        run.host.set(|w| {
            w.dry = (0, RECREATE.into());
            w.fault = fault;
        });
        let (_, result) = run.stage(true, false);
        let message = result.unwrap_err().message;
        assert!(
            message.contains("or Docker could not report which"),
            "{fault}: {message}"
        );
        let events = run.host.events();
        assert!(!events.contains(&"pull".to_owned()), "{fault}: {events:?}");
        assert!(
            !events.contains(&"recreate".to_owned()),
            "{fault}: {events:?}"
        );
        assert_eq!(
            events.contains(&"backup".to_owned()),
            backup,
            "{fault}: {events:?}"
        );
        assert_eq!(run.host.container_id().as_deref(), Some("old"), "{fault}");
    }
}

#[test]
fn a_tag_moved_during_the_backup_is_refused_before_the_recreate() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "moves-during-backup";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("now names another image"), "{message}");
    assert_eq!(run.host.events(), ["build", "backup", "put-back"]);
    assert_eq!(run.host.container_id().as_deref(), Some("old"));
    assert_eq!(run.host.tag(), RUNNING_IMAGE);
}

#[test]
fn postgres_on_an_unchecked_image_is_put_back() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "recreate-other-image";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("not sha256") || message.contains("that the installer checked"),
        "{message}"
    );
    assert!(
        message.contains("; it is running on its previous image again."),
        "{message}"
    );
    let events = run.host.events();
    assert_eq!(
        events[..5],
        ["build", "backup", "rollback-tag", "recreate", "restore"],
        "{events:?}"
    );
    assert!(!events.contains(&"others".to_owned()), "{events:?}");
}

#[test]
fn an_image_docker_cannot_report_after_the_recreate_is_named_and_put_back() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "inspect-after-recreate-fails";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.starts_with("PostgreSQL came up on an image Docker could not report, not "),
        "{message}"
    );
    let events = run.host.events();
    assert_eq!(
        events[..5],
        ["build", "backup", "rollback-tag", "recreate", "restore"],
        "{events:?}"
    );
}

#[test]
fn postgres_replaced_while_the_rest_starts_is_reported() {
    let run = Run::new();
    run.host.set(|w| w.fault = "others-replaces");
    let (_, result) = run.stage(false, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("changed while the rest of the stack started"),
        "{message}"
    );
}

#[test]
fn an_unhealthy_postgres_is_refused_before_anything_starts() {
    let run = Run::new();
    run.host.set(|w| w.health = "unhealthy".into());
    let (_, result) = run.stage(false, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("is not healthy"), "{message}");
    assert_eq!(run.host.events(), ["pg_isready"]);
}

#[test]
fn a_missing_image_is_pulled_before_the_probe() {
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.fault = "image-missing";
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(
        run.host.events(),
        ["pull", "backup", "rollback-tag", "recreate", "others"]
    );
}

#[test]
fn postgres_left_paused_is_named_with_its_fix() {
    let run = Run::new();
    run.host.set(|w| {
        w.dropped = true;
        w.fault = "unpause-fails";
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("docker unpause pseudolife-mcp-postgres"),
        "{message}"
    );
}

#[test]
fn a_failed_or_refused_pause_runs_no_unpause_and_refuses() {
    // A run cannot tell its own pause that took effect from another run's
    // pause holding the container for that run's copy: it undoes neither.
    for fault in ["pause-fails", "pause-refused"] {
        let run = Run::new();
        run.host.set(|w| {
            w.dropped = true;
            w.fault = fault;
        });
        for _ in 0..2 {
            let (_, result) = run.stage(true, false);
            let message = result.unwrap_err().message;
            assert!(
                message.starts_with("docker pause pseudolife-mcp-postgres failed")
                    && message.contains("may still have taken effect")
                    && message.contains("no other installer run is under way")
                    && message.contains("rerun the installer"),
                "{fault}: {message}"
            );
        }
        assert_eq!(run.host.events(), ["pause", "pause"], "{fault}");
        assert!(run.host.0.lock().unwrap().committed.is_none(), "{fault}");
    }
}

#[test]
fn a_paused_postgres_is_refused_before_anything_changes() {
    let run = Run::new();
    run.host
        .set(|w| w.container.as_mut().unwrap()["State"] = json!({"Paused": true}));
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("docker unpause pseudolife-mcp-postgres"),
        "{message}"
    );
    assert!(run.host.events().is_empty(), "{:?}", run.host.events());
    let calls = run.host.0.lock().unwrap().calls.clone();
    assert_eq!(calls, [["inspect", PG_CONTAINER]]);
}

#[test]
fn a_broken_healthcheck_allows_a_move_but_never_keeps_postgres() {
    // The server accepts connections but its healthcheck fails: a rerun
    // that replaces it (with a corrected override) goes on; one that would
    // keep it refuses, as the daemon's service_healthy dependency did.
    let run = Run::new();
    run.host.set(|w| {
        w.health = "unhealthy".into();
        w.fault = "accepts";
        w.dry = (0, RECREATE.into());
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(
        run.host.events(),
        ["pg_isready", "backup", "rollback-tag", "recreate", "others"]
    );
    let run = Run::new();
    run.host.set(|w| {
        w.health = "unhealthy".into();
        w.fault = "accepts";
    });
    let (_, result) = run.stage(false, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("is not healthy"), "{message}");
    assert_eq!(run.host.events(), ["pg_isready"]);
}

#[test]
fn a_stopped_container_whose_image_is_gone_is_refused_and_a_failed_build_leaves_it_stopped() {
    // Only a running container is paused and copied; the installer does not
    // start and stop PostgreSQL itself for a copy.
    let run = Run::new();
    run.host.set(|w| {
        w.dropped = true;
        w.status = "exited".into();
        w.health = String::new();
        w.container.as_mut().unwrap()["State"] = json!({"Running": false});
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(
        message.contains("docker start pseudolife-mcp-postgres"),
        "{message}"
    );
    assert!(run.host.events().is_empty(), "{:?}", run.host.events());
    // With its image still here, a stopped container starts only after the
    // build, so a failed build leaves it stopped.
    let run = Run::new();
    run.host.set(|w| {
        w.status = "exited".into();
        w.health = String::new();
        w.fault = "build-fails";
    });
    let (_, result) = run.stage(true, false);
    assert!(
        result
            .unwrap_err()
            .message
            .contains("docker compose build failed")
    );
    assert!(!run.host.events().contains(&"start".to_owned()));
}

#[test]
fn a_container_that_was_created_and_never_started_is_started() {
    // Issue #2867: an install that stopped between the two. Docker reports
    // no health for it, which is not a Docker that does not answer.
    let run = Run::new();
    run.host.set(|w| {
        w.status = "created".into();
        w.health = String::new();
        w.container.as_mut().unwrap()["State"] = json!({"Status": "created", "Running": false});
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(run.host.events(), ["start", "others"]);
}

#[test]
fn a_container_without_a_health_check_is_kept_once_the_server_accepts_connections() {
    let run = Run::new();
    run.host.set(|w| {
        w.health = String::new();
        w.fault = "recovering";
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(
        run.host.events(),
        ["pg_isready", "pg_isready", "pg_isready", "others"]
    );
    // One that never does is not healthy, and nothing else starts.
    let run = Run::new();
    run.host.set(|w| w.health = String::new());
    let (_, result) = run.stage(false, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("is not healthy"), "{message}");
    assert!(run.host.events().iter().all(|event| event == "pg_isready"));
}

#[test]
fn docker_health_is_waited_for_before_the_connections_fallback() {
    // pg_isready can answer before Docker's next probe: a probe that then
    // says healthy keeps PostgreSQL, the fallback is never the answer.
    let run = Run::new();
    run.host.set(|w| {
        w.health = "unhealthy".into();
        w.fault = "healthy-later";
    });
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(run.host.events(), ["others"]);
}

#[test]
fn a_stopped_postgres_this_run_started_is_stopped_again_on_a_refusal() {
    // M2: a refusal leaves PostgreSQL as the run found it, also when the
    // run had to start it to check and back it up.
    for (case, backup_fails, facts) in [
        ("facts differ", false, TRIXIE),
        ("backup fails", true, BOOKWORM),
    ] {
        let run = Run::new();
        run.host.set(|w| {
            w.status = "exited".into();
            w.health = String::new();
            w.dry = (0, RECREATE.into());
            w.image_facts = facts.into();
        });
        let (_, result) = run.stage(true, backup_fails);
        assert!(result.is_err(), "{case}");
        let events = run.host.events();
        let expected: &[&str] = if backup_fails {
            &["build", "start", "backup", "put-back", "stop"]
        } else {
            &["build", "start", "put-back", "stop"]
        };
        assert_eq!(events, expected, "{case}");
        assert_eq!(run.host.0.lock().unwrap().status, "exited", "{case}");
        assert_eq!(run.host.container_id().as_deref(), Some("old"), "{case}");
    }
    // A container that was running stays running after a refusal.
    let run = Run::new();
    run.host.set(|w| {
        w.dry = (0, RECREATE.into());
        w.image_facts = TRIXIE.into();
    });
    let (_, result) = run.stage(true, false);
    assert!(result.is_err());
    assert!(!run.host.events().contains(&"stop".to_owned()));
}

#[test]
fn an_unreadable_definition_hash_is_refused_and_moves_nothing() {
    // M4: without the hash update's recheck compares, the guarded path
    // cannot run, so the step refuses rather than guess "unchanged".
    let run = Run::new();
    run.host.set(|w| {
        w.hash = None;
        w.dry = (0, KEEP.into());
    });
    let (_, result) = run.stage(true, false);
    let message = result.unwrap_err().message;
    assert!(message.contains("could not compute"), "{message}");
    assert!(message.contains("rerun the installer"), "{message}");
    assert_eq!(run.host.events(), ["build", "put-back"]);
    assert_eq!(run.host.container_id().as_deref(), Some("old"));
}

#[test]
fn postgres_stays_up_once_services_start_on_it_and_an_unread_state_is_never_stopped() {
    // A failure after the rest of the stack began starting keeps the
    // PostgreSQL the daemon may already use.
    let run = Run::new();
    run.host.set(|w| {
        w.status = "exited".into();
        w.health = String::new();
        w.fault = "others-fails";
    });
    let (_, result) = run.stage(false, false);
    assert!(result.is_err());
    assert_eq!(run.host.events(), ["start", "others"]);
    // A state Docker would not report is not taken for stopped: no start,
    // so nothing for a refusal to stop.
    let run = Run::new();
    run.host.set(|w| {
        w.status = "restarting".into();
        w.dry = (0, RECREATE.into());
        w.image_facts = TRIXIE.into();
    });
    let (_, result) = run.stage(true, false);
    assert!(result.is_err());
    assert!(
        !run.host
            .events()
            .iter()
            .any(|e| e == "start" || e == "stop")
    );
}

#[test]
fn a_started_postgres_is_stopped_again_until_a_service_starts_or_the_recreate_runs() {
    // The stop stays armed through every refusal before the services' up:
    // a failed service listing, and a rollback overlay that cannot be
    // written (before any recreate).
    for (case, fault, dry) in [
        ("service listing fails", "services-fails", KEEP),
        ("overlay unwritable", "overlay", RECREATE),
    ] {
        let run = Run::new();
        run.host.set(|w| {
            w.status = "exited".into();
            w.health = String::new();
            w.fault = fault;
            w.dry = (0, dry.into());
        });
        let (_, result) = run.stage(false, false);
        assert!(result.is_err(), "{case}");
        let events = run.host.events();
        assert_eq!(
            events.last().map(String::as_str),
            Some("stop"),
            "{case}: {events:?}"
        );
        assert_eq!(run.host.0.lock().unwrap().status, "exited", "{case}");
    }
}

#[test]
fn an_unreadable_state_is_named_not_waited_on() {
    for fault in ["state-unreadable", "state-cut-short"] {
        let run = Run::new();
        run.host.set(|w| w.fault = fault);
        let (_, result) = run.stage(false, false);
        let message = result.unwrap_err().message;
        assert!(
            message.contains("could not report the state"),
            "{fault}: {message}"
        );
        assert!(run.host.events().is_empty());
    }
}

#[test]
fn a_briefly_unreadable_state_is_read_again() {
    let run = Run::new();
    run.host.set(|w| w.fault = "state-unreadable-briefly");
    let (_, result) = run.stage(false, false);
    result.unwrap();
    assert_eq!(run.host.events(), ["others"]);
}

#[test]
fn a_wait_on_postgres_ends_by_its_deadline_however_slowly_docker_answers() {
    // Each Docker call can take its own 60 s: the waits end by the poll
    // budget plus one call's timeout (180 s + 60 s by default), never after
    // their polls' timeouts add up.
    let u = Update::new(Options::default());
    let run = Run::new();
    let (_, stage) = bare_stage(&run);
    let left = stage.deadline(&u).duration_since(std::time::Instant::now());
    assert!(left <= std::time::Duration::from_secs(240), "{left:?}");
    assert!(left >= std::time::Duration::from_secs(239), "{left:?}");
}

#[test]
fn neither_wait_starts_another_docker_read_once_its_deadline_has_passed() {
    // With the deadline already passed (a Docker whose calls took their
    // full timeout), each wait makes its one read and stops: the state
    // re-read refuses an unreadable state, the health wait an unhealthy one.
    let state_reads = |run: &Run| {
        run.host
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c[0] == "inspect" && c.iter().any(|a| a.contains("State.Status")))
            .count()
    };
    let run = Run::new();
    run.host.set(|w| w.fault = "state-unreadable");
    let (mut u, mut stage) = bare_stage(&run);
    stage.expired = true;
    let message = stage.run(&mut u).unwrap_err().message;
    assert!(message.contains("could not report the state"), "{message}");
    assert_eq!(state_reads(&run), 1);
    let run = Run::new();
    run.host.set(|w| w.health = "starting".into());
    let (mut u, mut stage) = bare_stage(&run);
    stage.expired = true;
    let message = stage.run(&mut u).unwrap_err().message;
    assert!(message.contains("is not healthy"), "{message}");
    // One read to see it is running, one health poll.
    assert_eq!(state_reads(&run), 2);
}
