//! The memory bank of this computer: its programs in Docker go, the memory
//! stays.
//!
//! Containers, their network and their images are recognised by our Compose
//! project and by the containers that use them, never by a similar name.
//!
//! One function here can remove a volume, [`remove_models`]. It takes a
//! volume of downloaded files that our own Compose files declare, and only
//! while the volumes that hold the memory are known and it is none of them.
//! Those two are `external` to Compose, so they never carry its labels.
use super::files::{cause, containers, docker};
use super::{Machine, Plan};
use crate::cli::update::{
    DAEMON_CONTAINER, automatic_rollback, checkout_release_version, connection_fields, engine,
    kept_bank, plain_release, postgres::python_versioned_bundle, release, rollback_scope,
    version_key,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) const GROUP: &str = "Docker";
const PROJECT: &str = "pseudolife-mcp";
const PROJECT_LABEL: &str = "com.docker.compose.project";
const VOLUME_LABEL: &str = "com.docker.compose.volume";
const FILES_LABEL: &str = "com.docker.compose.project.config_files";
/// The volumes of downloaded models in our Compose files.
const MODELS: [&str; 2] = ["pseudolife_rust_models", "pseudolife_extractor_model"];
/// The names that the installers gave the volumes with the memory.
const MEMORY: [&str; 5] = [
    "pseudolife-mcp-bank",
    // What `ops/migrate-pg18.ps1` makes.
    "pseudolife-mcp-bank-pg18",
    "pseudolife-mcp-state",
    "ops_pseudolife_pgdata",
    "ops_pseudolife_data",
];
/// The label of the container that keeps the volumes in use, so that no
/// `docker volume prune` deletes them.
use crate::cli::restore_cli::keeper::LABEL as KEEPER;
/// The setting that says where the daemon finds its database.
const DATABASE: &str = "PSEUDOLIFE_MCP_DATABASE_URL";
/// Where a container has a volume of downloaded models.
const MODELS_FOLDERS: [&str; 2] = ["/models", "/extractor-model"];
/// The names of the bank's PostgreSQL in our Compose network.
const POSTGRES: [&str; 2] = ["pseudolife-pg", crate::cli::update::PG_CONTAINER];
/// The server of the local extractor. Its makers publish the image.
const EXTRACTOR: &str = "ghcr.io/ggml-org/llama.cpp";
/// The repositories of our images.
const REPOSITORIES: [&str; 6] = [
    "pseudolife-daemon",
    "pseudolife-pg",
    "pseudolife-extractor",
    "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust",
    "ghcr.io/pseudogiant-xr/pseudolife-pg",
    "ghcr.io/pseudogiant-xr/pseudolife-extractor",
];

/// What stays known about a bank after its containers are gone. No secret is
/// in it; the password is in a file of its own beside it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(super) struct Record {
    /// The volume that holds the memories, and the one with the server's
    /// settings.
    bank: Option<String>,
    state: Option<String>,
    /// Every volume our containers used, but for the downloaded models.
    memory: BTreeSet<String>,
    /// The images our containers ran, by name, with their IDs.
    images: Vec<(String, String)>,
    /// The checkout that the bank was installed from.
    checkout: Option<PathBuf>,
    /// The command that starts a bank which runs images built here.
    start: Option<String>,
    version: Option<String>,
    user: Option<String>,
    /// The port of this computer at which the bank answered.
    #[serde(default)]
    port: Option<u16>,
    /// The bank accepted the password that is kept beside this.
    proved: bool,
    /// The last backup, made just before the bank was stopped.
    #[serde(default)]
    backup: Option<Backup>,
}

/// A last backup, and the run of the bank that it was made of.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(super) struct Backup {
    /// When, in this computer's time, and as a number to compare.
    at: String,
    #[serde(default)]
    made: i64,
    /// The PostgreSQL container and its start. Once it started again, the
    /// bank can hold more than the backup does.
    container: String,
    started: String,
}

impl Backup {
    fn of(containers: &[Value]) -> Option<Self> {
        let postgres = containers
            .iter()
            .find(|container| holds_the_bank(container))?;
        Some(Self {
            at: chrono::Local::now().format("%-d %B %Y, %H:%M").to_string(),
            made: chrono::Utc::now().timestamp(),
            container: postgres["Id"].as_str()?.to_owned(),
            started: postgres["State"]["StartedAt"].as_str()?.to_owned(),
        })
    }

    /// The same backup, when `containers` are still in the run that it was
    /// made of.
    fn of_this_run(&self, containers: &[Value]) -> Option<Self> {
        let now = Self::of(containers)?;
        ((&now.container, &now.started) == (&self.container, &self.started)).then(|| self.clone())
    }

    /// Whether the bank did not run again since, as far as `containers` can
    /// tell: a run that was stopped in the middle can have removed them.
    fn still_holds(&self, containers: &[Value]) -> bool {
        containers
            .iter()
            .filter(|container| holds_the_bank(container))
            .all(|postgres| {
                postgres["State"]["Running"] != true
                    && postgres["Id"].as_str() == Some(&self.container)
                    && postgres["State"]["StartedAt"].as_str() == Some(&self.started)
            })
    }
}

/// The server's container: it has the folder with its settings.
fn holds_the_settings(container: &Value) -> bool {
    container["Mounts"]
        .as_array()
        .is_some_and(|mounts| mounts.iter().any(|mount| mount["Destination"] == "/data"))
}

/// Whether a container was made after `time`. An install makes the one that
/// keeps the volumes, so then the bank ran again.
fn made_after(container: &Value, time: i64) -> bool {
    container["Created"]
        .as_str()
        .and_then(|created| chrono::DateTime::parse_from_rfc3339(created).ok())
        .is_some_and(|created| created.timestamp() > time)
}

fn holds_the_bank(container: &Value) -> bool {
    volumes(container)
        .iter()
        .any(|(_, at)| at.starts_with("/var/lib/postgresql"))
}

pub(super) fn folder(machine: &Machine) -> PathBuf {
    // Never the one that `PSEUDOLIFE_MCP_DATA_DIR` names: nothing is written
    // there.
    kept_bank::folder(&machine.own())
}

fn record_file(machine: &Machine) -> PathBuf {
    folder(machine).join(kept_bank::RECORD)
}

pub(super) fn recorded(machine: &Machine) -> Option<Record> {
    serde_json::from_slice(&std::fs::read(record_file(machine)).ok()?).ok()
}

fn label<'a>(container: &'a Value, name: &str) -> Option<&'a str> {
    container["Config"]["Labels"][name]
        .as_str()
        .filter(|value| !value.is_empty())
}

fn name(container: &Value) -> &str {
    let name = container["Name"].as_str().unwrap_or_default();
    name.strip_prefix('/').unwrap_or(name)
}

/// The volumes of a container, with the folder each is at.
fn volumes(container: &Value) -> Vec<(String, String)> {
    container["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["Type"] == "volume")
        .filter_map(|mount| {
            let at = mount["Destination"].as_str()?.trim_end_matches('/');
            Some((mount["Name"].as_str()?.to_owned(), at.to_owned()))
        })
        .collect()
}

fn variable<'a>(container: &'a Value, name: &str) -> Option<&'a str> {
    container["Config"]["Env"]
        .as_array()?
        .iter()
        .filter_map(|line| line.as_str()?.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// Why this command must leave a container alone. `installed`: this
/// computer's own records name this very bank.
fn foreign(
    container: &Value,
    installed: bool,
    theirs: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    match label(container, PROJECT_LABEL) {
        Some(PROJECT) => {}
        Some(other) => {
            return Some(format!(
                "it belongs to the stack {other}; remove it with the tool that started it"
            ));
        }
        None => return Some("it was not started by Pseudolife's installer".into()),
    }
    // A stack manager gives its stack the same name, as the guide says.
    let Some(files) = label(container, FILES_LABEL) else {
        return Some("nothing says which files it was started with".into());
    };
    if let Some(file) = files
        .split(',')
        .find(|file| !our_compose_file(Path::new(file), installed))
    {
        return Some(format!(
            "it was started with {file}, which is not a file of Pseudolife's installer; remove it with the tool that started it"
        ));
    }
    let folder = label(container, "com.docker.compose.project.working_dir")?;
    theirs(Path::new(folder))
        .map(|why| format!("it was started from {folder}, {why}; remove it from there"))
}

/// Whether the installer or an update of ours started a bank with this file.
fn our_compose_file(file: &Path, installed: bool) -> bool {
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // The guide gives this one to a stack manager.
    if !name.starts_with("docker-compose") || name.starts_with("docker-compose.stack") {
        return false;
    }
    let folder = file.parent();
    let engine = folder.is_some_and(|folder| folder.ends_with("update-engine"));
    // People delete the checkout. Its path alone could also be one inside a
    // stack manager, so then our own record has to name the bank.
    let deleted = installed && folder.is_some_and(|ops| ops.ends_with("ops") && !ops.exists());
    engine || release::packaged_compose(file) || python_versioned_bundle(file) || deleted
}

/// The server's part of an engine selection, as its own container says it: the
/// installer starts that release again. Not what was accepted last, because an
/// install or an update can have stopped between the two.
fn selection_of(containers: &[Value]) -> Option<Value> {
    let daemon = containers.iter().find(|it| holds_the_settings(it))?;
    let mut labels = serde_json::Map::new();
    for name in [
        engine::ACTIVATION_LABEL,
        engine::ENGINE_LABEL,
        engine::RELEASE_LABEL,
    ] {
        labels.insert(name.into(), label(daemon, name)?.into());
    }
    (labels[engine::ENGINE_LABEL] == "rust").then(|| {
        serde_json::json!({
            "services": {"pseudolife-daemon": {"image": daemon["Config"]["Image"], "labels": labels}}
        })
    })
}

/// Whether an update stopped while the Rust server took over what the Python
/// one had kept. Only an update can go on with that, from its records here.
fn taking_over(machine: &Machine) -> bool {
    [machine.own(), machine.data.clone()]
        .iter()
        .any(|folder| folder.join("update-engine/pending-import").exists())
}

/// The PostgreSQL major and the Debian release of our image. A bank's text
/// indexes are sorted by the libraries of the system that made them.
const RELEASED: (&str, &str) = ("18", "12");

/// Why our PostgreSQL image must not open the bank of these containers. What
/// runs images that were built here is started with those again.
fn other_libraries(containers: &[Value]) -> Option<String> {
    let postgres = containers.iter().find(|it| holds_the_bank(it))?;
    let risk = "The installer opens the bank with the image of the release, and on other system libraries the bank's text indexes can be wrong";
    // The image sets it, so a container that does not run says it, too.
    let version = variable(postgres, "PG_VERSION").unwrap_or_default();
    let major = version.split(['.', '~']).next().unwrap_or_default();
    let system = version
        .rsplit_once(".pgdg")
        .and_then(|(_, rest)| rest.split('+').next())
        // Older images say 120 for Debian 12.
        .map(|system| system.get(..2).unwrap_or(system));
    let (ours, debian) = RELEASED;
    match system {
        Some(system) if (major, system) == RELEASED => None,
        Some(system) => Some(format!(
            "its PostgreSQL is version {major} on Debian {system}, and the image of the release has version {ours} on Debian {debian}. {risk}"
        )),
        None => Some(format!(
            "the system libraries of its PostgreSQL could not be read (the container {} does not say them in PG_VERSION). {risk}",
            name(postgres)
        )),
    }
}

/// Whether the record of an install on this computer names the bank of these
/// containers: by the mark that every start of its server gets, or by the
/// notes of an uninstall that was stopped.
fn installed_here(machine: &Machine, containers: &[Value]) -> bool {
    let marks: Vec<String> = [machine.own(), machine.data.clone()]
        .iter()
        .map(|folder| folder.join("update-engine/docker-compose.release-accepted.json"))
        .chain([folder(machine).join(kept_bank::ENGINE)])
        .filter_map(|file| {
            service(&file)?["labels"][engine::ACTIVATION_LABEL]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    containers.iter().any(|container| {
        label(container, engine::ACTIVATION_LABEL)
            .is_some_and(|mark| marks.iter().any(|ours| ours == mark))
    }) || recorded(machine).is_some_and(|earlier| {
        let now = describe(containers);
        // The extractor has no volume of the memory, but runs a noted image.
        let known = now.bank.is_some()
            || now.state.is_some()
            || now
                .images
                .iter()
                .any(|image| earlier.images.contains(image));
        known && same_bank(&earlier, &now)
    })
}

/// The daemon's part of an engine selection of ours.
fn service(file: &Path) -> Option<Value> {
    let text = std::fs::read(file).ok()?;
    let mut all: Value = serde_json::from_slice(&text).ok()?;
    Some(all["services"]["pseudolife-daemon"].take())
}

/// Why the folder a bank was started from is not this user's.
fn theirs(folder: &Path) -> Option<String> {
    let meta = match std::fs::metadata(folder) {
        Ok(meta) => meta,
        // People delete the checkout; nothing says then that it was not theirs.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("a folder that you may not read".into()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() {
            return Some("which belongs to another user".into());
        }
    }
    let _ = meta;
    None
}

fn inspect(names: &[String]) -> Result<Vec<Value>, String> {
    let mut words = vec!["inspect", "--type", "container"];
    words.extend(names.iter().map(String::as_str));
    let (code, said) = docker(&words, None);
    if code != 0 {
        return Err(cause(&said));
    }
    serde_json::from_str(&said).map_err(|_| "Docker's answer could not be read".into())
}

/// What must be known of a bank before its containers go.
fn describe(containers: &[Value]) -> Record {
    let mut record = Record::default();
    for container in containers {
        for (volume, at) in volumes(container) {
            match at.as_str() {
                at if MODELS_FOLDERS.contains(&at) => continue,
                "/var/lib/postgresql" | "/var/lib/postgresql/data" => {
                    record.bank = Some(volume.clone());
                }
                "/data" => {
                    record.state = Some(volume.clone());
                    record.port =
                        container["HostConfig"]["PortBindings"]["8765/tcp"][0]["HostPort"]
                            .as_str()
                            .and_then(|port| port.parse().ok());
                }
                _ => {}
            }
            record.memory.insert(volume);
        }
        if let (Some(image), Some(id), None) = (
            container["Config"]["Image"].as_str(),
            container["Image"].as_str(),
            not_ours(container),
        ) {
            record.images.push((image.to_owned(), id.to_owned()));
        }
        // After a release update the project's files are no checkout's; its
        // settings file still is.
        let settings = label(container, "com.docker.compose.project.environment_file");
        if let Some(ops) = settings
            .and_then(|file| Path::new(file).parent())
            .filter(|ops| ops.ends_with("ops"))
        {
            record.checkout = ops.parent().map(Path::to_owned);
        }
        if built_here(std::slice::from_ref(container)) {
            record.start = start(container, containers);
        }
        if let Some(version) = label(container, engine::RELEASE_LABEL) {
            record.version = Some(version.to_owned());
        }
    }
    record.images.sort();
    record.images.dedup();
    record
}

/// The image of a container, when a Compose file of the user's own beside ours
/// chose it, or can have built it under our name.
fn not_ours(container: &Value) -> Option<&str> {
    let image = container["Config"]["Image"].as_str()?;
    let named = image.split('@').next().unwrap_or(image);
    let repository = named.rsplit_once(':').map_or(named, |(name, _)| name);
    if !REPOSITORIES.contains(&repository) && repository != EXTRACTOR {
        return Some(image);
    }
    let own_file = label(container, FILES_LABEL)?.split(',').any(|file| {
        // The installer writes one, too, and says so in its first line.
        file.ends_with("docker-compose.override.yml")
            && !std::fs::read_to_string(file)
                .is_ok_and(|text| text.starts_with("# pseudolife-mcp install: managed override"))
    });
    (own_file && !repository.starts_with("ghcr.io/pseudogiant-xr/")).then_some(image)
}

/// Whether the bank runs images that were built on this computer.
fn built_here(containers: &[Value]) -> bool {
    containers.iter().any(|container| {
        label(container, engine::CHECKOUT_LABEL).is_some()
            && label(container, engine::RELEASE_LABEL).is_none()
    })
}

/// The Compose command that starts the containers again, with the files that
/// Compose noted when it made them; none when one of those is gone. An image
/// that is not here any more is made or fetched, but only where PostgreSQL's
/// has the libraries of ours: on others nothing but what ran may open the bank.
fn start(container: &Value, containers: &[Value]) -> Option<String> {
    let files = label(container, FILES_LABEL)?;
    let mut words = format!("docker compose -p {PROJECT}");
    for file in files.split(',') {
        words.push_str(&format!(
            " -f {}",
            quote(&lasting(container, Path::new(file))?)
        ));
    }
    if let Some(settings) = label(container, "com.docker.compose.project.environment_file") {
        let settings = Path::new(settings);
        if !settings.is_file() {
            return None;
        }
        words.push_str(&format!(" --env-file {}", quote(settings)));
    }
    words.push_str(" up -d");
    if !containers.iter().any(holds_the_bank) || other_libraries(containers).is_some() {
        words.push_str(" --no-build --pull never");
    }
    Some(words)
}

/// A file that a bank was started with. `update --checkout` starts it with a
/// file that it deletes at its end; what it accepted says the same, and both
/// carry the mark of that start.
fn lasting(container: &Value, file: &Path) -> Option<PathBuf> {
    if file.is_file() {
        return Some(file.to_owned());
    }
    let mark = label(container, engine::ACTIVATION_LABEL)?;
    let folder = file
        .parent()
        .filter(|_| file.ends_with("update-engine/docker-compose.engine-candidate.json"))?;
    [engine::SELECTION, engine::PYTHON_ACCEPTED]
        .iter()
        .filter_map(|accepted| Some(folder.join(Path::new(accepted).file_name()?)))
        .find(|accepted| {
            service(accepted)
                .is_some_and(|service| service["labels"][engine::ACTIVATION_LABEL] == mark)
        })
}

/// Whether two looks at a bank can have seen the same one: nothing that `now`
/// names is another than what was noted `earlier`.
fn same_bank(earlier: &Record, now: &Record) -> bool {
    (now.bank.is_none() || now.bank == earlier.bank)
        && (now.state.is_none() || now.state == earlier.state)
}

/// What the containers say about the bank, and what an earlier run wrote down
/// about this same one where they no longer say it: Docker can have removed
/// some of them and not the others.
fn completed(mut now: Record, earlier: Option<Record>) -> Record {
    let Some(earlier) = earlier.filter(|earlier| same_bank(earlier, &now)) else {
        return now;
    };
    if now.state.is_none() {
        // The daemon's container said these.
        now.start = earlier.start;
        now.version = earlier.version;
        now.port = earlier.port;
    } else if now.bank.is_none() {
        // PostgreSQL's container said whether an image may be fetched.
        now.start = earlier.start.or(now.start);
    }
    now.bank = now.bank.or(earlier.bank);
    now.state = now.state.or(earlier.state);
    now.checkout = now.checkout.or(earlier.checkout);
    now.memory.extend(earlier.memory);
    now.images.extend(earlier.images);
    now.images.sort();
    now.images.dedup();
    now.user = earlier.user;
    now.proved = earlier.proved;
    now.backup = earlier.backup;
    now
}

/// Why nobody can say what holds the memory: the bank had its PostgreSQL
/// here, and that container is gone, or the one of its server is.
fn lost(record: &Record, containers: &[Value]) -> bool {
    let elsewhere = containers
        .iter()
        .find_map(|container| variable(container, DATABASE))
        .and_then(connection_fields)
        .and_then(|fields| fields.get("host").cloned())
        .is_some_and(|host| !POSTGRES.contains(&host.as_str()));
    (record.bank.is_none() && !elsewhere)
        || (record.state.is_none() && !containers.iter().any(holds_the_settings))
}

/// The password in the first part of a `postgresql://` address, which
/// `connection_fields` leaves out.
fn password_of(url: &str) -> Option<String> {
    let base = url.split('?').next()?;
    let config = base.parse::<tokio_postgres::Config>().ok()?;
    String::from_utf8(config.get_password()?.to_vec()).ok()
}

/// The user and the password that the daemon opens the bank with, and
/// whether the bank accepted them just now: it can only while it runs.
fn password(containers: &[Value]) -> Result<(String, String, bool), String> {
    let find = |variable_name: &str| {
        containers
            .iter()
            .find_map(|container| variable(container, variable_name))
    };
    let url = find(DATABASE);
    let fields = url.and_then(connection_fields).unwrap_or_default();
    let user = fields
        .get("user")
        .cloned()
        .unwrap_or_else(|| "pseudolife".into());
    let password = fields
        .get("password")
        .cloned()
        .or_else(|| url.and_then(password_of))
        .or_else(|| find("POSTGRES_PASSWORD").map(str::to_owned))
        .ok_or("the bank's password could not be read from its containers")?;
    let Some(postgres) = postgres(containers) else {
        return Ok((user, password, false));
    };
    // The image trusts a connection from the container's own loopback.
    let address = postgres["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flat_map(|networks| networks.values())
        .filter_map(|network| network["IPAddress"].as_str())
        .find(|address| !address.is_empty())
        .ok_or("the bank's address in Docker could not be read")?;
    let mut environment: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    environment.insert("PGPASSWORD".into(), password.clone());
    let database = fields
        .get("dbname")
        .map_or("pseudolife_memory", String::as_str);
    let (code, said) = docker(
        &[
            "exec",
            "-e",
            "PGPASSWORD",
            name(postgres),
            "psql",
            "-h",
            address,
            "-U",
            &user,
            "-d",
            database,
            "-Atqc",
            "SELECT 1",
        ],
        Some(&environment),
    );
    if code == 0 {
        Ok((user, password, true))
    } else {
        Err(format!(
            "the bank did not accept the password that its server uses ({})",
            not_let_in(postgres, &said)
        ))
    }
}

/// Why PostgreSQL did not let `psql` in, which `said` this: the state of its
/// container, a reason of its own that is known here, or what Docker gives.
fn not_let_in(postgres: &Value, said: &str) -> String {
    const KNOWN: [&str; 4] = [
        "password authentication failed",
        "the database system is starting up",
        "the database system is shutting down",
        "Connection refused",
    ];
    for (state, shown) in [("Restarting", "restarting"), ("Paused", "paused")] {
        if postgres["State"][state] == true {
            return format!("its container is {shown}");
        }
    }
    if let Some(known) = KNOWN.iter().find(|known| said.contains(**known)) {
        (*known).into()
    } else if said.contains("psql: ") {
        format!("docker logs {} shows why", name(postgres))
    } else {
        cause(said)
    }
}

/// Why the notes about the bank `now` cannot be written: there are notes about
/// another one, whose password may be written down nowhere else.
fn written_over(
    machine: &Machine,
    earlier: Option<&Record>,
    now: &Record,
) -> Result<Option<String>, String> {
    let Some(earlier) = earlier.filter(|earlier| !same_bank(earlier, now)) else {
        return Ok(None);
    };
    let Some(bank) = earlier
        .bank
        .as_ref()
        .filter(|bank| now.bank.as_ref() != Some(bank))
    else {
        return Ok(None);
    };
    if !volume_names()?.contains(bank) {
        return Ok(None);
    }
    let folder = machine.shown(&folder(machine));
    Ok(Some(format!(
        "{folder} holds the password of another memory bank that is still on this computer (Docker volume {bank}), and this run would write over it. Move that folder to another place and run this again; to open that bank later, put the folder back first"
    )))
}

/// The user of the bank, and the settings file that opens it again; the last
/// says whether the bank accepted the password just now. `None` where the
/// notes of an earlier run have them, and the container of the daemon, which
/// knew them, is gone.
fn opens(
    record: &Record,
    containers: &[Value],
    noted: bool,
) -> Result<Option<(String, String, bool)>, String> {
    let daemon = containers
        .iter()
        .any(|container| variable(container, DATABASE).is_some());
    if noted && !daemon {
        return Ok(None);
    }
    let (user, password, proved) = password(containers)?;
    let mut lines = String::new();
    for (name, value) in [
        ("PSEUDOLIFE_BANK_VOLUME", record.bank.as_deref()),
        ("PSEUDOLIFE_STATE_VOLUME", record.state.as_deref()),
        ("POSTGRES_PASSWORD", Some(&password)),
    ] {
        if let Some(value) = value {
            lines.push_str(&format!("{name}={}\n", quoted(value)?));
        }
    }
    Ok(Some((user, lines, proved)))
}

/// Writes down what opens the bank again, for this user alone.
fn keep(machine: &Machine, containers: &[Value]) -> Result<(), String> {
    let now = describe(containers);
    let earlier = recorded(machine).filter(|earlier| same_bank(earlier, &now));
    let noted = earlier.is_some();
    let mut record = completed(now, earlier);
    let folder = folder(machine);
    let failed = |why: &str| format!("{}: {why}", folder.display());
    crate::board::state::private_dir(&folder).map_err(failed)?;
    // It makes files that only this user can read.
    let write = |name: &str, text: &str| {
        crate::cli::update::seams::write_atomic(&folder.join(name), text.as_bytes())
            .map_err(|why| failed(&why.to_string()))
    };
    if let Some((user, lines, proved)) = opens(&record, containers, noted)? {
        // A password that the bank accepted is never replaced by one that
        // nobody could try.
        if proved || !record.proved {
            write(kept_bank::PASSWORD, &lines)?;
            record.user = Some(user);
        }
        record.proved |= proved;
    }
    let made = machine.backed_up.borrow();
    record.backup = match &*made {
        // The bank can have started again between the backup and the lock.
        Some(backup) => backup.of_this_run(containers),
        None => record
            .backup
            .filter(|backup| backup.still_holds(containers)),
    };
    if record.start.is_some() {
        // It starts with images from here, never with a release.
        let _ = std::fs::remove_file(folder.join(kept_bank::ENGINE));
    } else if let Some(engine) = selection_of(containers) {
        write(kept_bank::ENGINE, &engine.to_string())?;
    }
    write(kept_bank::READ_ME, &read_me(machine, &record)?)?;
    // Last: with it a later run knows that the rest is written.
    let text = serde_json::to_string_pretty(&record).map_err(|why| why.to_string())?;
    write(kept_bank::RECORD, &text)
}

/// A value as Compose reads it from an env file, taken literally.
fn quoted(value: &str) -> Result<String, String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_.-+/=:@%".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        return Ok(value.to_owned());
    }
    if value.contains(['\'', '\n', '\r']) {
        return Err(
            "the bank's password holds a quote or a line end, which its settings file cannot hold"
                .into(),
        );
    }
    Ok(format!("'{value}'"))
}

const REPOSITORY: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP";

/// The guide's list of everything that holds the memory.
const COPIES: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/docs/guide/install-and-move.md#delete-the-memory";

/// A path as one word for the shell that the printed commands are for.
fn quote(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        for_powershell(&path)
    } else {
        crate::cli::update::seams::quote(&path)
    }
}

/// Whether a command that is printed names `folder` or something in it.
fn mentions(command: &str, folder: &Path) -> bool {
    command.contains(quote(folder).trim_matches('\''))
}

/// PowerShell ends a text in quotes at the typographic ones, too.
fn for_powershell(text: &str) -> String {
    let mut word = String::from("'");
    for letter in text.chars() {
        if matches!(letter, '\'' | '\u{2018}'..='\u{201B}') {
            word.push(letter);
        }
        word.push(letter);
    }
    word.push('\'');
    word
}

/// The command that gives a checkout the kept settings file.
fn put_back(machine: &Machine, settings: &Path) -> String {
    let kept = quote(&folder(machine).join(kept_bank::PASSWORD));
    let word = if cfg!(windows) { "copy" } else { "cp" };
    format!("{word} {kept} {}", quote(settings))
}

const INSTALLER: &str = if cfg!(windows) {
    "install.ps1"
} else {
    "install.sh"
};

/// The line that runs an installer, in the shell that ran this command.
fn run_it(installer: &Path) -> String {
    let quoted = quote(installer);
    if cfg!(windows) {
        format!("& {quoted}")
    } else {
        quoted
    }
}

/// How to open the bank again where its checkout still is.
fn way_back(machine: &Machine, record: &Record) -> String {
    if let Some(start) = &record.start {
        return format!("To use it again, run:\n  {start}\n");
    }
    let Some(checkout) = record
        .checkout
        .as_ref()
        .filter(|checkout| checkout.join("ops").join(INSTALLER).is_file())
    else {
        return String::new();
    };
    let run = run_it(&checkout.join("ops").join(INSTALLER));
    let settings = checkout.join("ops").join(".env");
    let run = if settings.is_file() {
        run
    } else {
        format!("{}\n  {run}", put_back(machine, &settings))
    };
    // An installer from before this command refuses a bank that nothing runs.
    let ours = env!("CARGO_PKG_VERSION");
    let knows = checkout_release_version(checkout)
        .ok()
        .flatten()
        .is_some_and(|version| version_key(&version) >= version_key(ours));
    if knows {
        return format!("To use it again, run the installer once more:\n  {run}\n");
    }
    let git = format!("git -C {}", quote(checkout));
    format!(
        "To use it again, run the installer of this version:\n  {git} fetch {REPOSITORY} tag v{ours}\n  {git} checkout v{ours}\n  {run}\n"
    )
}

fn read_me(machine: &Machine, record: &Record) -> Result<String, String> {
    let volume = |name: &Option<String>, what: &str| {
        name.as_ref()
            .map(|name| format!("  {name}  {what}\n"))
            .unwrap_or_default()
    };
    let names: Vec<&str> = [&record.bank, &record.state]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let version = record
        .version
        .as_ref()
        .map(|version| format!("Its last version was {version}.\n"))
        .unwrap_or_default();
    let checked = if record.proved {
        ""
    } else {
        "The bank did not run when it was written down, so nobody could check it.\n"
    };
    // With no last backup the container that protects the volumes stays.
    let keepers = if record.backup.is_some() {
        Vec::new()
    } else {
        keepers(record)?.0
    };
    let (first, prune) = if keepers.is_empty() {
        (
            String::new(),
            "Until you do that, \"docker volume prune -a\" would delete the memory.\n".to_owned(),
        )
    } else {
        let names = keepers.join(" ");
        (
            format!("  docker rm --force {names}\n"),
            format!(
                "The container {names} keeps \"docker volume prune -a\" from deleting the memory.\n"
            ),
        )
    };
    // Nothing but the images from here starts a bank that was built here.
    let cloned = if record.start.is_some() {
        String::new()
    } else {
        let ops = Path::new("Pseudolife-MCP").join("ops");
        format!(
            "If the folder that you installed from is gone:\n  git clone {REPOSITORY}\n  {}\n  {}\n\n",
            put_back(machine, &ops.join(".env")),
            run_it(&ops.join(INSTALLER))
        )
    };
    let all = if cfg!(windows) { "dir -Force" } else { "ls -A" };
    Ok(format!(
        "Your Pseudolife memory is still on this computer, in Docker volumes:\n\n{}{}\n{version}\
         The file ops.env in this folder holds the password of the bank. Only you\n\
         can read it. Keep it for as long as you keep the memory.\n{checked}\n\
         TO USE THE MEMORY AGAIN\n\n{}{cloned}\
         TO DELETE THE MEMORY FOR GOOD\n\n{first}  docker volume rm {}\n\n\
         Then delete these files in this folder, if they are there:\n\n\
         \x20 {}\n\
         \x20 each file whose name starts with .agent-state-\n\n\
         ops.env holds the password. A run that was stopped can leave a copy of it in\n\
         a file of the last kind; \"{all}\" lists those, too. Anything else in\n\
         this folder is not from this command: look at it before you delete it.\n\
         Backups are files of their own, in\n{}.\n\
         The guide lists where else copies of the memory and of the password can be:\n\
         {COPIES}\n\n{prune}",
        volume(&record.bank, "the memories"),
        volume(&record.state, "the settings of the memory server"),
        way_back(machine, record),
        names.join(" "),
        kept_bank::FILES.join("\n  "),
        machine.data.join("backups").display(),
    ))
}

/// The last words of a run that left a bank's memory here.
pub(super) fn farewell(machine: &Machine) -> Option<String> {
    let record = recorded(machine)?;
    record.bank.as_ref()?;
    // Without an answer it is the warning that is said.
    let (keepers, _) = keepers(&record).unwrap_or_default();
    let prune = if keepers.is_empty() {
        "\"docker volume prune -a\" would delete the memory, too.".to_owned()
    } else {
        let names = keepers.join(" ");
        format!(
            "There is no last backup of the bank as it is now, so the container {names} stays and runs on: it keeps \"docker volume prune -a\" from deleting the memory. To remove it: docker rm --force {names}"
        )
    };
    Some(format!(
        "Your memory is still on this computer.\n{}Everything about it, also how to delete it for good, is in\n  {}\nThat folder holds the bank's password. {prune}\n",
        way_back(machine, &record),
        folder(machine).join(kept_bank::READ_ME).display()
    ))
}

/// The lines of a Docker list. No answer is never an empty list: a step would
/// say that it removed what is still there.
fn list(words: &[&str]) -> Result<Vec<String>, String> {
    match docker(words, None) {
        (0, said) => Ok(said
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()),
        (_, said) => Err(format!("Docker did not answer: {}", cause(&said))),
    }
}

/// The containers that a filter finds, running or not.
fn found_by(filter: &str) -> Result<Vec<String>, String> {
    list(&["ps", "--all", "--filter", filter, "--format", "{{.Names}}"])
}

fn volume_names() -> Result<Vec<String>, String> {
    list(&["volume", "ls", "--format", "{{.Name}}"])
}

/// The networks that Compose made for our project: those that only the
/// containers in `going` use, and the others.
fn networks(going: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let filter = format!("label={PROJECT_LABEL}={PROJECT}");
    let (mut ours, mut used) = (Vec::new(), Vec::new());
    for name in list(&[
        "network",
        "ls",
        "--filter",
        &filter,
        "--format",
        "{{.Name}}",
    ])? {
        // Docker itself asks only for running ones, and a stopped container
        // does not start again without its network.
        let users = found_by(&format!("network={name}"))?;
        if users.iter().all(|user| going.contains(user)) {
            ours.push(name);
        } else {
            used.push(name);
        }
    }
    Ok((ours, used))
}

/// What the bank's server runs, when no server has that image: an update's tag
/// to go back to, for example. An earlier run noted it, if its container is
/// gone.
fn only_here(machine: &Machine, containers: &[Value]) -> Option<String> {
    let image = selection_of(containers)
        .map(|mut all| all["services"]["pseudolife-daemon"].take())
        .or_else(|| service(&folder(machine).join(kept_bank::ENGINE)))?["image"]
        .as_str()?
        .to_owned();
    let released = image
        .rsplit_once(':')
        .is_some_and(|(_, tag)| plain_release(tag));
    (!released).then_some(image)
}

/// The images to remove, by name: those our containers ran while the name
/// still means the same image, and the ones our updates kept to go back to.
///
/// An image that another container than those in `going` uses stays, and so
/// does the one that only this computer has and the bank needs (`needed`).
fn images(record: &Record, needed: Option<&str>, going: &[String]) -> Result<Vec<String>, String> {
    // Without them nothing here could start the bank again.
    if record.start.is_some() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for (name, id) in &record.images {
        let (code, said) = docker(&["image", "inspect", "--format", "{{.Id}}", name], None);
        if code == 0 {
            if said.trim() == id {
                found.push(name.clone());
            }
        } else if !said.to_lowercase().contains("no such") {
            return Err(format!("Docker did not answer: {}", cause(&said)));
        }
    }
    if let Some(state) = &record.state {
        let scope = rollback_scope(PROJECT, state);
        found.extend(all_images()?.into_iter().filter(|image| {
            image.split_once(':').is_some_and(|(repository, tag)| {
                REPOSITORIES.contains(&repository) && automatic_rollback(tag, &scope)
            })
        }));
    }
    found.sort();
    found.dedup();
    let mut unused = Vec::new();
    for image in found {
        if needed != Some(image.as_str())
            && found_by(&format!("ancestor={image}"))?
                .iter()
                .all(|user| going.contains(user))
        {
            unused.push(image);
        }
    }
    Ok(unused)
}

fn all_images() -> Result<Vec<String>, String> {
    list(&["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"])
}

/// The volumes of downloaded models that can go, and those that nobody can
/// tell from memory.
fn models(record: Option<&Record>) -> Result<(Vec<String>, Vec<String>), String> {
    let filter = format!("label={PROJECT_LABEL}={PROJECT}");
    let format = format!("{{{{.Name}}}}\t{{{{.Label \"{VOLUME_LABEL}\"}}}}");
    let named: Vec<String> = list(&["volume", "ls", "--filter", &filter, "--format", &format])?
        .iter()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(name, volume)| MODELS.contains(volume) && *name == format!("{PROJECT}_{volume}"))
        .map(|(name, _)| name.to_owned())
        .collect();
    let Some(record) = record.filter(|record| record.bank.is_some() && record.state.is_some())
    else {
        return Ok((Vec::new(), named));
    };
    Ok(named
        .into_iter()
        .partition(|name| !record.memory.contains(name)))
}

/// The only place in this program that removes a volume.
fn remove_models(record: &Record) -> Result<(), String> {
    for name in models(Some(record))?.0 {
        let (code, said) = docker(&["volume", "rm", &name], None);
        if code != 0 {
            return Err(format!(
                "the volume {name} could not be removed ({}). It holds only downloaded models; see what uses it with: docker ps --all --filter volume={name}",
                cause(&said)
            ));
        }
        crate::fault::point();
    }
    Ok(())
}

/// The containers that keep volumes in use: those that keep only this bank's,
/// and the others.
fn keepers(record: &Record) -> Result<(Vec<String>, Vec<String>), String> {
    let (mut ours, mut others) = (Vec::new(), Vec::new());
    for name in found_by(&format!("label={KEEPER}"))? {
        let found = inspect(std::slice::from_ref(&name))?;
        let kept: Vec<_> = found.iter().flat_map(volumes).collect();
        let only_ours = kept
            .iter()
            .all(|(volume, _)| record.memory.contains(volume));
        if only_ours && !kept.is_empty() {
            ours.push(name);
        } else {
            others.push(name);
        }
    }
    Ok((ours, others))
}

/// The bank's PostgreSQL while it runs; only then it can be asked anything.
fn postgres(containers: &[Value]) -> Option<&Value> {
    containers
        .iter()
        .find(|container| container["State"]["Running"] == true && holds_the_bank(container))
}

/// One last backup into the usual folder, where it removes no earlier one;
/// its exit code.
pub(super) fn last_backup() -> u8 {
    if cfg!(test) {
        return u8::from(docker(&["last-backup"], None).0 != 0);
    }
    use crate::cli::restore_cli::docker_backup::{Request, run};
    run(&Request {
        keep_days: 36500.0,
        ..Default::default()
    })
    .code
}

/// Without a last backup the container stays: from then on it is all that
/// stands between the memory and a clean-up of Docker.
fn remove_keepers(machine: &Machine) -> Result<(), String> {
    let Some(record) = recorded(machine).filter(|record| record.backup.is_some()) else {
        return Ok(());
    };
    for name in keepers(&record)?.0 {
        let (code, said) = docker(&["rm", "--force", &name], None);
        if code != 0 {
            return Err(format!(
                "Docker could not remove the container {name} ({}). To see why, run: docker rm --force {name}",
                cause(&said)
            ));
        }
    }
    Ok(())
}

fn names(containers: &[Value]) -> Vec<String> {
    containers
        .iter()
        .map(|container| name(container).to_owned())
        .collect()
}

/// The containers that a backup or a restore of this bank left when it was
/// stopped in the middle, by the label it gives them: the name of the bank's
/// server. Docker gives that name to one container only, and the caller knows
/// that it is no other bank's; it can be gone already. While this command
/// holds the update's lock, neither can run.
fn helpers() -> Result<Vec<String>, String> {
    let label = crate::cli::restore_cli::HELPER_LABEL;
    let filter = format!("label={label}");
    let format = format!("{{{{.Names}}}}\t{{{{.Label \"{label}\"}}}}");
    Ok(
        list(&["ps", "--all", "--filter", &filter, "--format", &format])?
            .iter()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, daemon)| *daemon == DAEMON_CONTAINER)
            .map(|(name, _)| name.to_owned())
            .collect(),
    )
}

/// The containers of the bank itself among `names`. The ones that only keep
/// its volumes go by a rule of their own, see [`remove_keepers`].
fn programs(names: &[String]) -> Result<Vec<Value>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut found = inspect(names)?;
    found.retain(|container| label(container, KEEPER).is_none());
    Ok(found)
}

/// The run of the bank that a backup is about to be made of.
pub(super) fn running_now() -> Option<Backup> {
    Backup::of(&programs(&containers().ok()??).ok()?)
}

/// Our containers, looked at again.
fn ours_now(machine: &Machine) -> Result<Vec<Value>, String> {
    let found = programs(&containers()?.unwrap_or_default())?;
    let installed = installed_here(machine, &found);
    match found
        .iter()
        .find_map(|container| foreign(container, installed, theirs))
    {
        Some(why) => Err(why),
        None => Ok(found),
    }
}

fn remove_containers(machine: &Machine) -> Result<(), String> {
    let found = ours_now(machine)?;
    if found.is_empty() {
        return Ok(());
    }
    keep(machine, &found).map_err(|why| {
        format!(
            "what opens the bank again could not be written down, so its containers stay ({why})"
        )
    })?;
    crate::fault::point();
    // Helpers first: what is left of a stopped removal is the bank's own.
    take_away(&[helpers()?, names(&found)].concat())
}

fn take_away(names: &[String]) -> Result<(), String> {
    // Postgres gets the time to end by itself.
    for verb in [&["stop", "-t", "60"][..], &["rm"]] {
        let mut words = verb.to_vec();
        words.extend(names.iter().map(String::as_str));
        let (code, said) = docker(&words, None);
        if code != 0 {
            return Err(format!(
                "Docker could not {0} the containers ({1}). To see why, run: docker {0} {2}",
                verb[0],
                cause(&said),
                names.join(" ")
            ));
        }
        crate::fault::point();
    }
    Ok(())
}

/// What there is of a bank here. `running`: our containers' names. Says
/// whether the records of its programs can go with them.
pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>, running: &[String]) -> bool {
    look(machine, plan, running).unwrap_or_else(|why| {
        plan.refuse(format!(
            "what is here of the memory bank could not be looked at ({why}). Run this again once Docker answers"
        ));
        false
    })
}

fn look<'a>(machine: &'a Machine, plan: &mut Plan<'a>, running: &[String]) -> Result<bool, String> {
    let earlier = recorded(machine);
    let found = programs(running)?;
    let running = names(&found);
    let record = if found.is_empty() {
        earlier
    } else {
        let installed = installed_here(machine, &found);
        let foreign: Vec<_> = found
            .iter()
            .filter_map(|container| {
                let why = foreign(container, installed, theirs)?;
                Some((name(container), why))
            })
            .collect();
        if !foreign.is_empty() {
            for (name, why) in foreign {
                plan.stays(GROUP, format!("the container {name} ({why})"));
            }
            return Ok(false);
        }
        let now = describe(&found);
        if let Some(why) = written_over(machine, earlier.as_ref(), &now)? {
            plan.refuse(why);
        }
        let noted = earlier.filter(|earlier| same_bank(earlier, &now));
        let is_noted = noted.is_some();
        let mut now = completed(now, noted);
        let stuck = if lost(&now, &found) {
            Some(format!(
                "the container of its PostgreSQL or the one of its server is not there, because its install did not finish or something removed it, so nothing says which Docker volume holds what. {}, then run this again",
                match found
                    .iter()
                    .filter(|it| built_here(std::slice::from_ref(it)))
                    .find_map(|it| start(it, &found))
                {
                    Some(start) => format!("Start the whole bank with: {start}"),
                    None => "Run its installer again, which finishes it".into(),
                }
            ))
        } else if built_here(&found) && now.start.is_none() {
            Some("it runs images that were built on this computer, and a file that starts them is gone. Run pseudolife-mcp update --checkout with the folder that it was built in, then run this again".into())
        } else if now.start.is_some() {
            None
        } else if taking_over(machine) {
            Some("an update stopped while the new server took over the data of the old one. Run pseudolife-mcp update, which goes on with it, then run this again".into())
        } else if found.iter().any(holds_the_settings) && selection_of(&found).is_none() {
            Some("its server is not a release of the Rust server, and the installer starts no other. Run pseudolife-mcp update, which moves the bank to one, then run this again".into())
        } else {
            other_libraries(&found)
        };
        // Before anything goes, also for --dry-run.
        let unsure = match stuck {
            Some(why) => Some(why),
            None => opens(&now, &found, is_noted)
                .err()
                .map(|why| format!("{why}. Once that is solved, run this again")),
        };
        if let Some(why) = unsure {
            plan.refuse(format!(
                "the memory bank could not be opened again safely: {why}. To remove only the apps' entries, the background jobs and the program, run: pseudolife-mcp uninstall --clients-only"
            ));
            name_memory(plan, &now)?;
            return Ok(false);
        }
        for (name, image) in found
            .iter()
            .filter_map(|container| Some((self::name(container), not_ours(container)?)))
        {
            plan.stays(
                GROUP,
                format!("the image {image} of {name} (a Compose file of your own may have chosen or built it)"),
            );
        }
        plan.backup = postgres(&found).is_some();
        now.backup = now.backup.filter(|backup| backup.still_holds(&found));
        plan.step(
            GROUP,
            format!("the container(s) {}", running.join(", ")),
            move || remove_containers(machine),
        );
        Some(now)
    };
    let Some(mut record) = record else {
        return gone_before(plan);
    };
    if let (true, Some(backup)) = (running.is_empty(), &record.backup) {
        let kept = keepers(&record)?.0;
        if !kept.is_empty()
            && inspect(&kept)?
                .iter()
                .any(|keeper| made_after(keeper, backup.made))
        {
            record.backup = None;
        }
    }
    let record = record;
    // Only now: a bank that has to stay keeps its address.
    super::forwards::add(plan, record.port, true);
    let firewall = std::fs::read_to_string("/etc/ufw/ufw.conf").unwrap_or_default();
    if firewall.lines().any(|line| line.trim() == "ENABLED=yes") {
        plan.stays(
            "Network",
            "a firewall rule, if you let the installer add one (only root can see it). To find it: sudo ufw status numbered, the comment is 'pseudolife dream shim'; to remove it: sudo ufw delete <number>",
        );
    }
    let mut users = running.clone();
    let helpers = helpers()?;
    if running.is_empty() && !helpers.is_empty() {
        plan.step(GROUP, "what a stopped backup left there", || {
            take_away(&self::helpers()?)
        });
    } else if !helpers.is_empty() {
        // A note, because one can appear until the lock is held, and the list
        // of what goes must not change by that.
        plan.notes.push(format!(
            "A backup that was stopped left the container(s) {}; they go with the bank's.",
            helpers.join(", ")
        ));
    }
    users.extend(helpers);
    let (own_network, used) = networks(&users)?;
    for name in used {
        plan.stays(
            GROUP,
            format!("the network {name}: a container that is not this bank's uses it"),
        );
    }
    if !own_network.is_empty() {
        let users = users.clone();
        plan.step(GROUP, "their network", move || {
            for name in networks(&users)?.0 {
                let (code, said) = docker(&["network", "rm", &name], None);
                if code != 0 {
                    return Err(format!(
                        "the network {name} could not be removed ({}). See what uses it with: docker network inspect {name}",
                        cause(&said)
                    ));
                }
            }
            Ok(())
        });
    }
    let (keepers, others) = keepers(&record)?;
    for name in others {
        plan.stays(
            GROUP,
            format!("the container {name}: it keeps volumes that are not this bank's"),
        );
    }
    if !keepers.is_empty() {
        let names = keepers.join(", ");
        if plan.backup || record.backup.is_some() {
            users.extend(keepers);
            plan.step(
                GROUP,
                format!("the container {names}, once the last backup is made"),
                move || remove_keepers(machine),
            );
        } else {
            plan.stays(
                GROUP,
                format!(
                    "the container {names}: the bank does not run, so no last backup can be made, and this container keeps the memory safe from docker volume prune. To remove it: docker rm --force {names}"
                ),
            );
        }
    }
    let needed = only_here(machine, &found);
    let going = images(&record, needed.as_deref(), &users)?;
    if !going.is_empty() {
        let (record, needed) = (record.clone(), needed.clone());
        // No count: any container that ends before the second look changes it.
        plan.step(GROUP, "their images", move || {
            for image in images(&record, needed.as_deref(), &[])? {
                // Without force: an image that something else uses stays.
                let _ = docker(&["image", "rm", &image], None);
            }
            Ok(())
        });
    }
    let images = all_images()?;
    let needed = needed.filter(|image| images.contains(image));
    if let Some(image) = &needed {
        plan.stays(
            GROUP,
            format!("the image {image} (the bank needs it to start again, and no server has it)"),
        );
    }
    let others = images
        .iter()
        .filter(|image| {
            !going.contains(image)
                && needed.as_ref() != Some(image)
                && image
                    .split_once(':')
                    .is_some_and(|(repository, _)| REPOSITORIES.contains(&repository))
        })
        .count();
    if others > 0 {
        plan.stays(
            GROUP,
            if record.start.is_some() {
                format!(
                    "{others} image(s) that were built on this computer (without them the bank could not be started again)"
                )
            } else {
                format!(
                    "{others} other image(s) of Pseudolife that this install did not use (docker image ls shows them)"
                )
            },
        );
    }
    let (models, unknown) = models(Some(&record))?;
    for name in unknown {
        plan.stays(GROUP, unsure(&name));
    }
    if !models.is_empty() {
        let record = record.clone();
        plan.step(
            GROUP,
            format!("the downloaded models (volume {})", models.join(", ")),
            move || remove_models(&record),
        );
    }
    for (volume, what) in [
        (&record.bank, "the memories"),
        (&record.state, "the memory server's settings"),
    ] {
        if let Some(volume) = volume {
            plan.stays("Your memory", format!("Docker volume {volume} ({what})"));
        }
    }
    name_memory(plan, &record)?;
    let settings = record
        .checkout
        .as_ref()
        .map(|checkout| checkout.join("ops").join(".env"))
        .filter(|settings| settings.is_file());
    if let Some(settings) = settings {
        plan.stays(
            "Your memory",
            format!("{} (the bank's password)", machine.shown(&settings)),
        );
    }
    // The command that starts the bank again can need them.
    Ok(!record
        .start
        .is_some_and(|start| mentions(&start, &machine.data)))
}

/// Somebody removed the bank's containers, and nothing wrote down what they
/// used. The records of its release stay, because the installer opens the
/// bank again with them; so does all else of it, and its address.
fn gone_before(plan: &mut Plan<'_>) -> Result<bool, String> {
    let (networks, used) = networks(&[])?;
    for name in networks.into_iter().chain(used) {
        plan.stays(GROUP, format!("the network {name}"));
    }
    let keepers = found_by(&format!("label={KEEPER}"))?;
    for name in &keepers {
        plan.stays(
            GROUP,
            format!(
                "the container {name}: it keeps the memory safe from docker volume prune. To remove it: docker rm --force {name}"
            ),
        );
    }
    for name in models(None)?.1 {
        plan.stays(GROUP, unsure(&name));
    }
    name_memory(plan, &Record::default())?;
    super::forwards::add(plan, None, false);
    let prune = if keepers.is_empty() {
        " Until then, \"docker volume prune -a\" would delete its memory."
    } else {
        ""
    };
    plan.notes.push(format!(
        "The containers of this computer's memory bank were removed before, so its records stay: the bank is started again with them, the same way as until now.{prune}"
    ));
    Ok(false)
}

/// The volumes beside those of `record` that hold a bank by the name that an
/// installer gave them.
fn name_memory(plan: &mut Plan<'_>, record: &Record) -> Result<(), String> {
    for name in volume_names()? {
        if MEMORY.contains(&name.as_str()) && !record.memory.contains(&name) {
            plan.stays(
                "Your memory",
                format!("Docker volume {name} (by its name it holds a bank)"),
            );
        }
    }
    Ok(())
}

fn unsure(name: &str) -> String {
    format!(
        "the volume {name} (it should hold only downloaded models, but nobody can tell here which volumes hold your memory)"
    )
}

#[cfg(test)]
#[path = "stack_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "way_back_tests.rs"]
mod way_back_tests;
