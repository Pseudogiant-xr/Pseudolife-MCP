//! `pseudolife-mcp installer postgres --plan start|build --repo R --env-file F
//! --override O [--overlay X]...`: stage 7 of the native installers, where
//! they bring the Docker stack up (issue #2363).
//!
//! With no PostgreSQL container of this stack (a fresh install: none by its
//! name or its Compose labels), or a stack whose definition has no
//! PostgreSQL service, it runs the stack's `up -d --build` or
//! `up -d --no-build` as the installers did before. A PostgreSQL container
//! under another name is refused: update's steps work on its usual name.
//!
//! With one, PostgreSQL is kept out of the stack's `up`: every other service
//! is named with `--no-deps`. The container moves only here, and only after
//! the steps release-mode update takes before it moves PostgreSQL
//! (`update::postgres`): the checks that the definition can start on the
//! bank, the image facts probe, a checked backup and a rollback tag, then a
//! recreate that waits for the same cluster and restores the previous image
//! when it fails. Whether Compose would replace the container is Compose's
//! own answer (`up --dry-run`) together with its config-hash label; a dry
//! run that cannot be read counts as "would replace", and a definition hash
//! that cannot be read is refused. A rerun that would not replace it takes no
//! backup and leaves the container as it is.
//!
//! When it refuses before the recreate and before the other services' `up`,
//! PostgreSQL's container is the one it found, in the state it found it (one
//! this run started is stopped again), the PostgreSQL service's image tag is
//! pointed back at the image that container runs, or at the kept copy where
//! the containerd store dropped that image (so a hand `up` cannot pick the
//! unchecked build; a re-point that fails or cannot be tried is named), no
//! other container was started or recreated (a missing daemon's container
//! may have been created, not started), and the installer records no
//! success, so its next run checks again.
use super::{engine::LOCAL_PG, state::compose_args};
use crate::cli::extractor_model::{Move, Outcome};
use crate::cli::update::{
    DAEMON_CONTAINER, DAEMON_SERVICE, Options, PG_CONTAINER, Update, UpdateError, data_dir,
    engine::compose_config,
    images::PG_IMAGE,
    postgres::{CONFIG_HASH, PG_SERVICE, rollback_reference},
    provider_env,
    seams::{Environment, stamp},
};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::PathBuf,
};

const USAGE: &str = "usage: pseudolife-mcp installer postgres --plan start|build --repo REPO --env-file FILE --override FILE [--overlay FILE]...";
const RERUN: &str = "the installer";
/// The refusal for a stopped PostgreSQL container whose image is gone and
/// has no kept copy: only a running container is paused and copied.
const STOPPED_IMAGE_GONE: &str = "The image PostgreSQL's stopped container was created from is no longer on this host (the containerd image store drops it once a build moves its tag), and the installer keeps a copy for rollback only of a running container, which it pauses while it copies; start it (docker start pseudolife-mcp-postgres), then rerun the installer.";
/// Names the container an image kept with `docker commit` was copied from.
const ANCHOR_LABEL: &str = "io.pseudolife.installer.container";

#[derive(Debug, Default)]
struct Args {
    build: bool,
    repo: PathBuf,
    env_file: PathBuf,
    override_file: PathBuf,
    overlays: Vec<PathBuf>,
}

fn parse(args: &[String], planned: bool) -> std::result::Result<Args, String> {
    let mut parsed = Args::default();
    let (mut plan, mut repo, mut env_file, mut override_file) = (None, None, None, None);
    let mut items = args.iter();
    while let Some(flag) = items.next() {
        let value = items
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .clone();
        match flag.as_str() {
            "--plan" if planned => plan = Some(value),
            "--repo" => repo = Some(PathBuf::from(value)),
            "--env-file" => env_file = Some(PathBuf::from(value)),
            "--override" => override_file = Some(PathBuf::from(value)),
            "--overlay" => parsed.overlays.push(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    parsed.build = match plan.as_deref() {
        Some("build") => true,
        Some("start") => false,
        None if !planned => false,
        _ => return Err("--plan must be start or build".into()),
    };
    parsed.repo = repo.ok_or("--repo is required")?;
    parsed.env_file = env_file.ok_or("--env-file is required")?;
    parsed.override_file = override_file.ok_or("--override is required")?;
    Ok(parsed)
}

/// Exit 0 once the stack is up, 1 when it refused or failed (the reason on
/// stderr; an interrupt during the recreate exits 128 + its signal), 2 for a
/// usage error.
pub(super) fn run(args: &[String]) -> u8 {
    let args = match parse(args, true) {
        Ok(args) => args,
        Err(message) => {
            let _ = writeln!(io::stderr().lock(), "{message}\n{USAGE}");
            return 2;
        }
    };
    let mut update = Update::new(Options {
        rollback_suffix: format!("pre-install-{}", stamp()),
        ..Options::default()
    });
    update.rerun_hint = Some(RERUN);
    // The environment installer/state.rs, preflight.rs and volumes.rs render
    // the stack in too: state.rs compares its hashes with this `up`'s.
    let mut env: Environment = std::env::vars().collect();
    provider_env::leave_to_file(std::slice::from_ref(&args.env_file), &mut env);
    provider_env::note_unused(&mut update, std::slice::from_ref(&args.env_file));
    let stage = Stage {
        compose: compose_args(
            &args.repo,
            &args.env_file,
            &args.override_file,
            &args.overlays,
        ),
        env,
        build: args.build,
        repo: args.repo,
        #[cfg(test)]
        backup: None,
        #[cfg(test)]
        expired: false,
    };
    match stage.run(&mut update) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{}", error.message);
            if error.exit_code >= 128 {
                error.exit_code
            } else {
                1
            }
        }
    }
}

/// `pseudolife-mcp installer extractor-model --repo R --env-file F --override
/// O [--overlay X]...`, before anything compares or starts the stack
/// (`extractor_model`): exit 0 to start it as its files say, 10 to add
/// ops/docker-compose.keep-extractor.yml, because the extractor stays on the
/// image an older release built, 12 to add
/// ops/docker-compose.keep-extractor-build.yml, because it stays on one that
/// the user built, 1 with a refusal on stderr.
pub(super) fn extractor_model(args: &[String]) -> u8 {
    let args = match parse(args, false) {
        Ok(args) => args,
        Err(message) => {
            let _ = writeln!(
                io::stderr().lock(),
                "{message}\nusage: pseudolife-mcp installer extractor-model --repo REPO --env-file FILE --override FILE [--overlay FILE]..."
            );
            return 2;
        }
    };
    let mut env: Environment = std::env::vars().collect();
    provider_env::leave_to_file(std::slice::from_ref(&args.env_file), &mut env);
    let step = Move {
        compose: &compose_args(
            &args.repo,
            &args.env_file,
            &args.override_file,
            &args.overlays,
        ),
        env: &env,
        data: &data_dir(),
        installer: true,
    };
    match step.run(&mut Update::new(Options::default())) {
        Ok(Outcome::Kept) => 10,
        Ok(Outcome::KeptBuild) => 12,
        Ok(_) => 0,
        Err(message) => {
            let _ = writeln!(io::stderr().lock(), "{message}");
            1
        }
    }
}

type Result<T> = std::result::Result<T, UpdateError>;
#[cfg(test)]
pub(crate) type BackupProbe = Box<dyn Fn(&mut Update) -> Result<()>>;

/// Today's rendering with PostgreSQL's mounts cut to the targets the
/// running container has: what update's mount check compares against as
/// the definition the container was created from, whose files a checkout no
/// longer has. Binds keep Compose's spelling (inspect can report a Docker
/// Desktop path for one), and a mount today's files add is new, so one
/// nested over the bank is refused.
pub(crate) fn running_mounts(config: &Value, running: &Value) -> Value {
    let targets: Vec<&str> = running["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["Destination"].as_str())
        .collect();
    let mut previous = config.clone();
    if let Some(volumes) = previous["services"][PG_SERVICE]["volumes"].as_array_mut() {
        volumes.retain(|v| v["target"].as_str().is_some_and(|t| targets.contains(&t)));
    }
    previous
}

/// One `docker diff` line that is only PostgreSQL's runtime state, never
/// bank data: its socket directory and the socket and lock files in it,
/// what a healthy container's writable layer holds (measured on Docker 29
/// with the classic and the containerd image store, 13 December 2026), or a
/// deletion. Anything else is refused.
pub(crate) fn runtime_only(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return true;
    }
    let Some((kind, path)) = line.split_once(' ') else {
        return false;
    };
    let socket = |dir: &str| {
        path.strip_prefix(dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|name| !name.contains('/') && name.starts_with(".s.PGSQL."))
    };
    match kind {
        "D" => true,
        "C" if matches!(
            path,
            "/run" | "/var" | "/var/run" | "/run/postgresql" | "/var/run/postgresql"
        ) =>
        {
            true
        }
        "A" | "C" => socket("/run/postgresql") || socket("/var/run/postgresql"),
        _ => false,
    }
}

/// Compose's own answer to "would `up` replace PostgreSQL's container": true
/// only when the dry run exited 0 and every line it printed about the
/// container says `Running` (measured on Docker Compose 5.8 with the classic
/// and the containerd image store, 13 December 2026: an unchanged rebuild
/// prints `Running`, a changed base image or definition `Recreate`, a
/// stopped container no line). Anything else is "would replace".
pub(crate) fn dry_run_keeps(code: i32, output: &str) -> bool {
    let words: Vec<&str> = output
        .lines()
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            tokens
                .windows(3)
                .find(|w| w[0] == "Container" && w[1] == PG_CONTAINER)
                .map(|w| w[2])
        })
        .collect();
    code == 0 && !words.is_empty() && words.iter().all(|word| *word == "Running")
}

pub(crate) struct Stage {
    /// The arguments after `docker compose` the installers use.
    pub compose: Vec<String>,
    pub env: Environment,
    /// The installer's plan is `build` (else `start`).
    pub build: bool,
    pub repo: PathBuf,
    /// Stands in for the backup, which runs the checkout's script.
    #[cfg(test)]
    pub backup: Option<BackupProbe>,
    /// Stands in for a Docker so slow the waits' deadline has passed.
    #[cfg(test)]
    pub expired: bool,
}

/// The image under whose name the one that PostgreSQL runs is kept: one name
/// for every release's image, because one for each would keep them all.
fn anchored(image: &str) -> &str {
    if image.starts_with(&format!("{PG_IMAGE}:")) {
        LOCAL_PG
    } else {
        image
    }
}

impl Stage {
    fn compose(&self, tail: &[&str]) -> Vec<String> {
        let mut args = vec!["compose".to_owned()];
        args.extend(self.compose.iter().cloned());
        args.extend(tail.iter().map(|s| (*s).to_owned()));
        args
    }

    /// `docker compose ... <tail>`, its output on the terminal.
    fn compose_streamed(&self, u: &Update, tail: &[&str]) -> i32 {
        u.command(&self.compose(tail), Some(&self.env), 7200, true)
            .0
    }

    /// Stage 7. Every refusal ends by naming the installer: update's shared
    /// refusals say what to fix, and some say "retry" or nothing more.
    pub(crate) fn run(&self, u: &mut Update) -> Result<()> {
        self.stage(u).map_err(|mut error| {
            if !error.message.contains("the installer") {
                let message = error.message.trim_end().trim_end_matches('.');
                error.message = format!("{message}. Then rerun the installer.");
            }
            error
        })
    }

    fn stage(&self, u: &mut Update) -> Result<()> {
        let (code, out) = u.docker_call(&["inspect", PG_CONTAINER]);
        let container = serde_json::from_str::<Value>(out.trim())
            .ok()
            .and_then(|v| v.as_array().and_then(|a| a.first()).cloned())
            .filter(|_| code == 0);
        let Some(container) = container else {
            if code != 0 && crate::pg::resolution::says_no_container(&out) {
                // Compose finds the service's container by its labels, not
                // its name: one under another name would be replaced by the
                // whole stack's `up`.
                let (code, names) = u.docker_call(&[
                    "ps",
                    "-a",
                    "--filter",
                    "label=com.docker.compose.project=pseudolife-mcp",
                    "--filter",
                    &format!("label=com.docker.compose.service={PG_SERVICE}"),
                    // A `compose run` one-off is no service container: `up`
                    // ignores it, so a repair must too.
                    "--filter",
                    "label=com.docker.compose.oneoff=False",
                    "--format",
                    "{{.Names}}",
                ]);
                let names = names.trim();
                if code == 0 && names.is_empty() {
                    return self.whole_stack(u);
                }
                return Err(UpdateError::new(if code == 0 {
                    format!(
                        "This stack's PostgreSQL container is named {}, and the installer moves PostgreSQL only as {PG_CONTAINER}, the name update's checks and backup work with; remove the container_name override for {PG_SERVICE}, then rerun the installer. Nothing was started.",
                        names.lines().next().unwrap_or(names)
                    )
                } else {
                    "Docker could not list this stack's containers (docker ps), so the installer cannot tell whether starting the stack would replace PostgreSQL; check docker info, then rerun the installer. Nothing was started.".to_owned()
                }));
            }
            return Err(UpdateError::new(format!(
                "Docker could not describe the {PG_CONTAINER} container (docker inspect), so the installer cannot tell whether starting the stack would replace it; check docker info, then rerun the installer. Nothing was started."
            )));
        };
        if container["State"]["Paused"].as_bool() == Some(true) {
            return Err(UpdateError::new(super::preflight::PAUSED));
        }
        let config = compose_config(
            u,
            &self.compose,
            &self.env,
            "Cannot render the stack's Compose configuration (docker compose config); check ops/.env and the override files, then rerun the installer. Nothing was started.",
        )?;
        if !config["services"][PG_SERVICE].is_object() {
            // The stack's definition has no PostgreSQL (an external
            // database): its `up` cannot reach this container.
            return self.whole_stack(u);
        }
        if let Some(name) = config["services"][PG_SERVICE]["container_name"]
            .as_str()
            .filter(|name| *name != PG_CONTAINER)
        {
            return Err(UpdateError::new(format!(
                "This stack names its PostgreSQL container {name}, and the installer moves PostgreSQL only as {PG_CONTAINER}, the name update's checks and backup work with; remove the container_name override for {PG_SERVICE}, then rerun the installer. Nothing was started."
            )));
        }
        let labels = &container["Config"]["Labels"];
        let label = |key: &str| labels[key].as_str().unwrap_or("").to_owned();
        let (project, service) = (
            label("com.docker.compose.project"),
            label("com.docker.compose.service"),
        );
        if project != "pseudolife-mcp" || service != PG_SERVICE {
            return Err(UpdateError::new(format!(
                "The {PG_CONTAINER} container belongs to Compose project {project:?} service {service:?}, not this stack's pseudolife-mcp {PG_SERVICE}; start that stack with its own compose file. Nothing was started."
            )));
        }
        let id = container["Id"].as_str().unwrap_or("").to_owned();
        let anchor = self.anchor(u, &config, &container)?;
        // Only a build moves the tag; a start leaves it to whoever moved it.
        let tag = Tag::of(&config, self.build, &id, &anchor);
        if self.build {
            u.step("building the stack's images (no container changes yet)...");
            if self.compose_streamed(u, &["build"]) != 0 {
                tag.put_back(u);
                return Err(UpdateError::new(
                    "docker compose build failed (its output is above); fix the build error and rerun the installer. No container was changed.",
                ));
            }
        }
        // Set while a PostgreSQL this run started has nothing started on it.
        let mut stop = false;
        let result = self.postgres(u, &config, &id, &anchor, &mut stop);
        if result.is_err() {
            tag.put_back(u);
            if stop {
                Self::stop_again(u, &id);
            }
        }
        result
    }

    /// A refusal leaves PostgreSQL as this run found it: the container it
    /// started is stopped again (with the recreate's grace period), when it
    /// is still that container.
    fn stop_again(u: &mut Update, id: &str) {
        let (now, status, _) = u.postgres_state();
        if now != id || status != "running" {
            return;
        }
        let stop = ["stop", "--time", "120", id].map(str::to_owned);
        if u.command(&stop, None, 300, false).0 == 0 {
            u.step(format!(
                "stopped {PG_CONTAINER} again, as this run found it"
            ));
        } else {
            u.warn(format!(
                "could not stop {PG_CONTAINER} again after this run started it; run docker stop {PG_CONTAINER} if it should stay stopped"
            ));
        }
    }

    /// The stack's whole `up`, as the installers ran it before issue #2363.
    fn whole_stack(&self, u: &Update) -> Result<()> {
        let build = if self.build { "--build" } else { "--no-build" };
        if self.compose_streamed(u, &["up", "-d", build]) != 0 {
            return Err(UpdateError::new(
                "docker compose up failed (its output is above); fix the error it names and rerun the installer.",
            ));
        }
        Ok(())
    }

    /// The services the stack's `up` starts, as Compose resolves them (its
    /// profiles, from the environment or the env file), but PostgreSQL.
    fn services(&self, u: &Update) -> Result<Vec<String>> {
        let (code, out) = u.command(
            &self.compose(&["config", "--services"]),
            Some(&self.env),
            60,
            false,
        );
        if code != 0 {
            return Err(UpdateError::new(
                "Cannot list the stack's services (docker compose config --services); check ops/.env and the override files, then rerun the installer. PostgreSQL's container was not changed.",
            ));
        }
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != PG_SERVICE)
            .map(str::to_owned)
            .collect())
    }

    /// Every service of the stack but PostgreSQL, without touching it.
    fn others(&self, u: &mut Update, postgres: &str, stop: &mut bool) -> Result<()> {
        let services = self.services(u)?;
        // From here services may start on PostgreSQL: a refusal keeps it up.
        *stop = false;
        if !services.is_empty() {
            let mut tail = vec!["up", "-d", "--no-build", "--no-deps"];
            tail.extend(services.iter().map(String::as_str));
            if self.compose_streamed(u, &tail) != 0 {
                return Err(UpdateError::new(
                    "docker compose up failed (its output is above); PostgreSQL's container was not changed by it. Fix the error it names and rerun the installer.",
                ));
            }
        }
        let (now, _, _) = u.postgres_state();
        if now != postgres {
            return Err(UpdateError::new(format!(
                "PostgreSQL's container changed while the rest of the stack started (it was {}, it is now {}), which the installer never does; check docker ps -a, and report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues before rerunning the installer.",
                short(postgres),
                if now.is_empty() {
                    "gone".to_owned()
                } else {
                    short(&now)
                }
            )));
        }
        Ok(())
    }

    /// When a wait on PostgreSQL ends however slowly Docker answers: the poll
    /// budget (health retries x 4 x their delay, 180 s by default) plus one
    /// call's timeout, so an unattended run never hangs on it.
    fn deadline(&self, u: &Update) -> std::time::Instant {
        #[cfg(test)]
        if self.expired {
            return std::time::Instant::now();
        }
        let polls = u.o.health_retries.saturating_mul(4).max(1) as u64;
        std::time::Instant::now()
            + std::time::Duration::from_millis(polls.saturating_mul(u.o.health_delay_ms))
            + std::time::Duration::from_secs(60)
    }

    /// Starts the container recorded (never a new one) when Docker reports it
    /// stopped; `true` only when this run started it. An unreadable state is
    /// never taken for stopped.
    fn start_if_stopped(&self, u: &mut Update, id: &str) -> Result<bool> {
        // A Docker that stops answering for a moment gets the health wait's
        // budget before its silence is the refusal.
        let mut state = u.postgres_state();
        let deadline = self.deadline(u);
        for _ in 0..u.o.health_retries.saturating_mul(4) {
            if !state.1.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(u.o.health_delay_ms));
            state = u.postgres_state();
        }
        let (now, status, _) = state;
        if status.is_empty() {
            return Err(UpdateError::new(format!(
                "Docker could not report the state of the {PG_CONTAINER} container (docker inspect); check docker info, then rerun the installer. Nothing else was started."
            )));
        }
        if now != id || !matches!(status.as_str(), "exited" | "created") {
            return Ok(false);
        }
        u.step(format!(
            "starting the stopped {PG_CONTAINER} container ({status})..."
        ));
        if u.docker_call(&["start", id]).0 != 0 {
            return Err(UpdateError::new(format!(
                "Docker could not start the stopped {PG_CONTAINER} container ({status}); see docker logs {PG_CONTAINER}, start it, then rerun the installer. Nothing else was started."
            )));
        }
        Ok(true)
    }

    /// Waits until the container serves, as the daemon's `service_healthy` dependency
    /// made the stack's `up` wait (a server in crash recovery runs before it
    /// accepts connections). `false` when its healthcheck fails while the
    /// server accepts connections: enough to back it up and replace it (an
    /// override a rerun corrects), never to keep it.
    fn running(&self, u: &mut Update, id: &str) -> Result<bool> {
        // Docker's own verdict is waited for over the whole budget: a server
        // can accept connections before the next scheduled probe says so.
        let polls = u.o.health_retries.saturating_mul(4).max(1);
        let deadline = self.deadline(u);
        let mut state = (String::new(), String::new(), String::new());
        for poll in 0..polls {
            if poll > 0 && std::time::Instant::now() >= deadline {
                break;
            }
            state = u.postgres_state();
            let (now, status, health) = &state;
            // A container without a healthcheck: the server itself says
            // when it accepts connections.
            if now == id
                && status == "running"
                && (health == "healthy"
                    || health.is_empty()
                        && u.docker_call(&["exec", PG_CONTAINER, "pg_isready", "-q"]).0 == 0)
            {
                return Ok(true);
            }
            if poll + 1 < polls {
                std::thread::sleep(std::time::Duration::from_millis(u.o.health_delay_ms));
            }
        }
        // Docker stayed with "unhealthy": one probe of the server itself.
        let (now, status, health) = &state;
        if now == id
            && status == "running"
            && health == "unhealthy"
            && u.docker_call(&["exec", PG_CONTAINER, "pg_isready", "-q"]).0 == 0
        {
            return Ok(false);
        }
        Err(UpdateError::new(format!(
            "the {PG_CONTAINER} container is not healthy; see docker logs {PG_CONTAINER}, then rerun the installer. Nothing else was started."
        )))
    }

    /// The image PostgreSQL runs, kept under a name of its own
    /// (`<image>-installer-running`, for a release's image the local build's
    /// name) before a build moves the service's tag: the containerd image
    /// store drops an image once its last name moves, and the rollback tag is
    /// made from it. Where that store already
    /// dropped it (a build by an earlier installer), the container itself is
    /// kept with `docker commit`, once per container, paused from the check
    /// of what it holds to the end of the copy. Returns the kept image's id.
    fn anchor(&self, u: &mut Update, config: &Value, container: &Value) -> Result<String> {
        let image = config["services"][PG_SERVICE]["image"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(PG_SERVICE);
        let name = rollback_reference(anchored(image), "installer-running");
        let running = container["Image"].as_str().unwrap_or("");
        let id = container["Id"].as_str().unwrap_or("");
        let failed = || {
            UpdateError::new(format!(
                "Docker could not keep the image PostgreSQL runs as {name}, which the installer needs to roll PostgreSQL back; check docker image ls and free disk space, then rerun the installer. Nothing was started."
            ))
        };
        let last = |out: &str| out.trim().lines().last().unwrap_or("").trim().to_owned();
        if !running.is_empty()
            && u.docker_call(&["image", "inspect", "-f", "{{.Id}}", running])
                .0
                == 0
        {
            if u.docker_call(&["tag", running, &name]).0 != 0 {
                return Err(failed());
            }
            return Ok(running.to_owned());
        }
        let format = format!("{{{{index .Config.Labels \"{ANCHOR_LABEL}\"}}}}|{{{{.Id}}}}");
        let (code, out) = u.docker_call(&["image", "inspect", "-f", &format, &name]);
        if code == 0
            && let Some((owner, kept)) = last(&out).split_once('|')
            && owner == id
            && kept.starts_with("sha256:")
        {
            return Ok(kept.to_owned());
        }
        // A copy holds the container's writable layer: only when that layer
        // holds nothing but PostgreSQL's runtime files can it carry no bank
        // data (a data directory off its volume, a dump left in /tmp). The
        // container is paused from that check to the end of the copy, so
        // nothing (a backup's dump) is written in between.
        let kept = |u: &Update| {
            let (code, out) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", &name]);
            let kept = last(&out);
            if code != 0 || !kept.starts_with("sha256:") {
                return Err(failed());
            }
            Ok(kept)
        };
        // Docker pauses only a running container, and only a paused one is
        // copied: the installer does not start and stop PostgreSQL itself.
        if container["State"]["Running"].as_bool() != Some(true) {
            return Err(UpdateError::new(format!(
                "{STOPPED_IMAGE_GONE} PostgreSQL was not changed."
            )));
        }
        let (copied, unpaused) = u.postgres_paused(id, |u| Self::copy(u, id, &name, &failed))?;
        if !unpaused {
            return Err(UpdateError::new(format!(
                "Docker could not unpause {PG_CONTAINER} after keeping a copy of it; run docker unpause {PG_CONTAINER}, then rerun the installer."
            )));
        }
        copied?;
        kept(u)
    }

    /// The paused container's copy, made only when `docker diff` lists
    /// nothing but PostgreSQL's runtime files. The copy carries no password:
    /// a restore sets the definition's own.
    fn copy(u: &mut Update, id: &str, name: &str, failed: &dyn Fn() -> UpdateError) -> Result<()> {
        let (code, diff) = u.docker_call(&["diff", id]);
        let other: Vec<&str> = diff.lines().filter(|l| !runtime_only(l)).collect();
        if code != 0 || !other.is_empty() {
            let shown = other
                .iter()
                .take(5)
                .map(|l| l.trim())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(UpdateError::new(format!(
                "the image PostgreSQL runs is no longer on this host (the containerd image store drops it once a build moves its tag), and the installer keeps a copy of its container for rollback only while that container holds nothing but PostgreSQL's socket files outside its volumes; {}, which could be bank data, so it made no copy. PostgreSQL and the daemon were left as they were. See docker diff {PG_CONTAINER}; once it lists only /run/postgresql, rerun the installer.",
                if code != 0 {
                    "Docker could not list what it holds".to_owned()
                } else {
                    format!("it holds {shown}")
                }
            )));
        }
        u.step(format!(
            "the image PostgreSQL runs is no longer on this host (the containerd image store drops it once a build moves its tag); keeping a copy of its container as {name} for rollback (PostgreSQL is paused meanwhile)..."
        ));
        let label = format!("LABEL {ANCHOR_LABEL}={id}");
        let commit = [
            "commit",
            "--pause=false",
            "--change",
            &label,
            "--change",
            "ENV POSTGRES_PASSWORD=",
            id,
            name,
        ]
        .map(str::to_owned);
        if u.command(&commit, None, 600, false).0 != 0 {
            return Err(failed());
        }
        Ok(())
    }

    /// PostgreSQL is started if it was stopped, then kept or moved. `stop`
    /// says a refusal should stop it again: this run started it, and nothing
    /// has been started on it or replaced it since.
    fn postgres(
        &self,
        u: &mut Update,
        config: &Value,
        id: &str,
        anchor: &str,
        stop: &mut bool,
    ) -> Result<()> {
        *stop = self.start_if_stopped(u, id)?;
        let healthy = self.running(u, id)?;
        self.keep_or_move(u, config, id, anchor, healthy, stop)
    }

    fn keep_or_move(
        &self,
        u: &mut Update,
        config: &Value,
        id: &str,
        anchor: &str,
        healthy: bool,
        stop: &mut bool,
    ) -> Result<()> {
        let running = crate::cli::update::engine::inspect(u, PG_CONTAINER).map_err(|_| {
            UpdateError::new(format!(
                "Docker could not describe the {PG_CONTAINER} container (docker inspect); check docker info, then rerun the installer. Nothing else was started."
            ))
        })?;
        let label = running["Config"]["Labels"][CONFIG_HASH]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let hash = u.postgres_hash(&self.compose, &self.env);
        // `--progress` is a flag of `docker compose` itself, ahead of `up`.
        let mut dry = vec!["compose".to_owned(), "--progress".into(), "plain".into()];
        dry.extend(self.compose.iter().cloned());
        dry.extend(["up", "--dry-run", "--no-build", "--no-deps", PG_SERVICE].map(str::to_owned));
        let (code, out) = u.command_stderr(&dry, Some(&self.env), 300);
        let keeps = dry_run_keeps(code, &out);
        let why = match (&hash, keeps) {
            (Some(hash), true) if !label.is_empty() && *hash == label => None,
            (Some(hash), _) if !label.is_empty() && *hash != label => {
                Some("its definition changed".to_owned())
            }
            (_, false) if code == 0 && out.contains(PG_CONTAINER) => {
                Some("Compose would recreate it".to_owned())
            }
            _ => Some(
                "the installer could not tell whether Compose would keep it, so it takes the same steps"
                    .to_owned(),
            ),
        };
        let Some(why) = why else {
            if !healthy {
                return Err(UpdateError::new(format!(
                    "the {PG_CONTAINER} container is not healthy (its healthcheck fails), and this run would keep it as it is; see docker logs {PG_CONTAINER}, then rerun the installer. Nothing else was started."
                )));
            }
            u.step("PostgreSQL container unchanged; leaving it as it is");
            return self.others(u, id, stop);
        };
        let Some(hash) = hash else {
            return Err(UpdateError::new(format!(
                "Docker Compose could not compute the {PG_SERVICE} definition's hash (docker compose config --hash {PG_SERVICE}); check ops/.env and the override files, then rerun the installer. Nothing was started."
            )));
        };
        u.step(format!(
            "PostgreSQL's container would be replaced ({why}); checking the new image and backing up the bank first, as pseudolife-mcp update does"
        ));
        let mut plan = u.postgres_checks(
            &running,
            self.compose.clone(),
            self.compose.clone(),
            hash.clone(),
            hash,
            &self.env,
            Some(running_mounts(config, &running)),
        )?;
        plan.force_recreate = true;
        // The rollback tag names the kept image, which this host still has.
        plan.image_id = anchor.to_owned();
        let probed = self.image(u, &plan.image)?;
        if let Some(differ) = u.postgres_probe(&plan)? {
            return Err(UpdateError::new(differ.installer_text(&plan.image)));
        }
        // "Missing" is only a listing that succeeded and named no container:
        // a read that fails is refused, never taken for missing.
        let filter = format!("name=^{DAEMON_CONTAINER}$");
        let (code, out) = u.docker_call(&["ps", "-aq", "--filter", &filter]);
        if code != 0 {
            return Err(UpdateError::new(
                "Docker could not list the daemon's container (docker ps failed), so the installer created no container; PostgreSQL was not changed. Rerun the installer once Docker answers.",
            ));
        }
        if out.trim().is_empty() {
            // The backup checks the daemon's container (its free space, its
            // state volume): with none, it is created first, not started, so
            // no daemon runs on the bank before the backup.
            u.step("the daemon container is missing; creating it without starting it, so the backup can check it");
            if self.compose_streamed(
                u,
                &[
                    "up",
                    "--no-start",
                    "--no-build",
                    "--no-deps",
                    DAEMON_SERVICE,
                ],
            ) != 0
            {
                return Err(UpdateError::new(
                    "docker compose could not create the daemon's container (its output is above); fix the error it names and rerun the installer. PostgreSQL was not changed.",
                ));
            }
        }
        // The image the probe checked must still be the one the definition
        // names, before the backup and again after it, just before the
        // recreate: another build or pull since would start an unchecked image.
        // Read only: a read that fails refuses, and nothing is pulled here.
        let unchanged = |u: &mut Update| -> Result<()> {
            let (code, out) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", &plan.image]);
            if code != 0 || out.trim().lines().last().unwrap_or("").trim() != probed {
                return Err(UpdateError::new(format!(
                    "{} now names another image than the one the installer checked, or Docker could not report which (another build or pull may have run meanwhile); PostgreSQL was not changed. Rerun the installer once that has finished.",
                    plan.image
                )));
            }
            Ok(())
        };
        unchanged(u)?;
        self.backup(u, config)?;
        let daemon = crate::cli::update::engine::inspect(u, DAEMON_CONTAINER)
            .ok()
            .and_then(|d| d["Id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| DAEMON_CONTAINER.to_owned());
        unchanged(u)?;
        // `stop` stays armed: once the recreate runs, the container is
        // another one and the stop-again check leaves it.
        let restore = u.postgres_apply(&plan, &daemon)?;
        let (now, _, _) = u.postgres_state();
        let image = crate::cli::update::engine::inspect(u, PG_CONTAINER)
            .ok()
            .and_then(|c| c["Image"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if image != probed {
            // An image the probe never checked (or one Docker cannot report)
            // must not keep the bank.
            let came = match image.as_str() {
                "" => "an image Docker could not report".to_owned(),
                id => format!("image {}", short(id)),
            };
            let back = match u.postgres_put_back(&plan, None) {
                Ok(()) => "it is running on its previous image again".to_owned(),
                Err(failed) => format!(
                    "bringing it back on its previous image failed too ({}); bring it back with:\n      {restore}\n",
                    failed.why
                ),
            };
            return Err(UpdateError::new(format!(
                "PostgreSQL came up on {came}, not {} that the installer checked; {back}. Nothing else was started; rerun the installer.",
                short(&probed)
            )));
        }
        self.others(u, &now, stop)?;
        u.step(format!(
            "PostgreSQL on its previous image, if it is wanted back:\n      {restore}"
        ));
        Ok(())
    }

    /// Release-mode update's backup: the checkout's script, checked for a
    /// complete dump in the directory it wrote to.
    fn backup(&self, u: &mut Update, config: &Value) -> Result<()> {
        #[cfg(test)]
        if let Some(backup) = &self.backup {
            return backup(u);
        }
        u.ordinary_backup(Some(&self.repo), config, PG_CONTAINER, DAEMON_CONTAINER)
            .map(|_| ())
    }

    /// The id of the image the definition names, pulled first when this host
    /// does not have it (an override naming a registry image).
    fn image(&self, u: &mut Update, image: &str) -> Result<String> {
        let local = |u: &Update| {
            let (code, out) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
            let id = out.trim().lines().last().unwrap_or("").trim().to_owned();
            (code == 0 && id.starts_with("sha256:")).then_some(id)
        };
        if let Some(id) = local(u) {
            return Ok(id);
        }
        u.step(format!("pulling {image} (PostgreSQL's image)..."));
        let _ = self.compose_streamed(u, &["pull", PG_SERVICE]);
        local(u).ok_or_else(|| {
            UpdateError::new(format!(
                "the PostgreSQL image {image} is not on this host and could not be pulled; check this host reaches its registry, then rerun the installer. Nothing was started."
            ))
        })
    }
}

/// The PostgreSQL service's image tag when the stack builds it: a build
/// moves the tag before anything is checked, so a refusal points it back.
struct Tag {
    image: Option<String>,
    /// The container PostgreSQL ran in before this run, and its kept image.
    container: String,
    anchor: String,
}

impl Tag {
    fn of(config: &Value, building: bool, container: &str, anchor: &str) -> Self {
        let service = &config["services"][PG_SERVICE];
        let built = building
            && service
                .get("build")
                .is_some_and(|b| !b.is_null() && b != &Value::Bool(false));
        Self {
            image: built
                .then(|| service["image"].as_str().map(str::to_owned))
                .flatten()
                .filter(|s| !s.is_empty()),
            container: container.to_owned(),
            anchor: anchor.to_owned(),
        }
    }

    /// Points the tag at the image PostgreSQL's container runs now: the kept
    /// image while it is still the container this run found, else the image
    /// of the container that replaced it.
    fn put_back(&self, u: &mut Update) {
        let Some(tag) = &self.image else { return };
        let (code, out) = u.docker_call(&["inspect", "-f", "{{.Id}}|{{.Image}}", PG_CONTAINER]);
        let line = out.trim().lines().last().unwrap_or("").trim().to_owned();
        let running = match line.split_once('|').filter(|_| code == 0) {
            Some((now, _)) if now == self.container => self.anchor.clone(),
            Some((_, image)) => image.to_owned(),
            None => String::new(),
        };
        if !running.starts_with("sha256:") {
            u.warn(format!(
                "could not read the image PostgreSQL runs, so {tag} may still name this run's unchecked build; until the installer succeeds, start the stack only through the installer"
            ));
            return;
        }
        let (code, out) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", tag]);
        if code == 0 && out.trim() == running {
            return;
        }
        if u.docker_call(&["tag", &running, tag]).0 == 0 {
            u.step(format!(
                "{tag} points at the image PostgreSQL runs again ({}), so nothing starts the unchecked build",
                short(&running)
            ));
        } else {
            u.warn(format!(
                "could not point {tag} back at the image PostgreSQL runs ({}); until the installer succeeds, start the stack only through the installer",
                short(&running)
            ));
        }
    }
}

fn short(id: &str) -> String {
    id.trim_start_matches("sha256:").chars().take(12).collect()
}

#[cfg(test)]
#[path = "postgres_tests.rs"]
mod tests;
