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
use super::files::{containers, docker};
use super::{Machine, Plan};
use crate::cli::update::{
    automatic_rollback, checkout_release_version, kept_bank, rollback_scope, version_key,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) const GROUP: &str = "Docker";
const PROJECT: &str = "pseudolife-mcp";
const PROJECT_LABEL: &str = "com.docker.compose.project";
const VOLUME_LABEL: &str = "com.docker.compose.volume";
/// The volumes of downloaded models in our Compose files.
const MODELS: [&str; 2] = ["pseudolife_rust_models", "pseudolife_extractor_model"];
/// The names that the installers gave the volumes with the memory.
const MEMORY: [&str; 4] = [
    "pseudolife-mcp-bank",
    "pseudolife-mcp-state",
    "ops_pseudolife_pgdata",
    "ops_pseudolife_data",
];
/// The label of the container that keeps the volumes in use, so that no
/// `docker volume prune` deletes them.
use crate::cli::restore_cli::keeper::LABEL as KEEPER;
/// Where a container has such a volume.
const MODELS_FOLDERS: [&str; 2] = ["/models", "/extractor-model"];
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
    /// The bank accepted the password that is kept beside this.
    proved: bool,
    /// The last backup, made just before the bank was stopped.
    #[serde(default)]
    backup: Option<Backup>,
}

/// A last backup, and the run of the bank that it was made of.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Backup {
    /// When, in this computer's time.
    at: String,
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
            container: postgres["Id"].as_str()?.to_owned(),
            started: postgres["State"]["StartedAt"].as_str()?.to_owned(),
        })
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

/// Why this command must leave a container alone.
fn foreign(container: &Value, theirs: impl Fn(&Path) -> Option<String>) -> Option<String> {
    match label(container, PROJECT_LABEL) {
        Some(PROJECT) => {}
        Some(other) => {
            return Some(format!(
                "it belongs to the stack {other}; remove it with the tool that started it"
            ));
        }
        None => return Some("it was not started by Pseudolife's installer".into()),
    }
    let folder = label(container, "com.docker.compose.project.working_dir")?;
    theirs(Path::new(folder))
        .map(|why| format!("it was started from {folder}, {why}; remove it from there"))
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
        return Err(said.lines().next().unwrap_or_default().trim().to_owned());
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
                "/data" => record.state = Some(volume.clone()),
                _ => {}
            }
            record.memory.insert(volume);
        }
        if let (Some(image), Some(id)) = (
            container["Config"]["Image"].as_str(),
            container["Image"].as_str(),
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
        let built = label(container, "org.pseudolife.checkout").is_some()
            && label(container, "org.pseudolife.release").is_none();
        if built {
            record.start = start(container);
        }
        if let Some(version) = label(container, "org.pseudolife.release") {
            record.version = Some(version.to_owned());
        }
    }
    record.images.sort();
    record.images.dedup();
    record
}

/// The Compose command that starts the containers again from the images that
/// are here, with the files that Compose noted when it made them.
fn start(container: &Value) -> Option<String> {
    let quote = |path: &str| crate::cli::update::seams::quote(path);
    let files = label(container, "com.docker.compose.project.config_files")?;
    let mut words = format!("docker compose -p {PROJECT}");
    for file in files.split(',') {
        words.push_str(&format!(" -f {}", quote(file)));
    }
    if let Some(settings) = label(container, "com.docker.compose.project.environment_file") {
        words.push_str(&format!(" --env-file {}", quote(settings)));
    }
    words.push_str(" up -d --no-build --pull never");
    Some(words)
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
    let url = find("PSEUDOLIFE_MCP_DATABASE_URL");
    let fields = url
        .and_then(crate::cli::update::connection_fields)
        .unwrap_or_default();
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
    let (code, _) = docker(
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
        Err("the bank did not accept the password that its server uses".into())
    }
}

/// Why the notes about the bank `now` cannot be written: there are notes about
/// another one, whose password may be written down nowhere else.
fn written_over(machine: &Machine, earlier: Option<&Record>, now: &Record) -> Option<String> {
    let bank = earlier?.bank.as_ref()?;
    if now.bank.as_ref() == Some(bank) || docker(&["volume", "inspect", bank], None).0 != 0 {
        return None;
    }
    let folder = machine.shown(&folder(machine));
    Some(format!(
        "{folder} holds the password of another memory bank that is still on this computer (Docker volume {bank}), and this run would write over it. Move that folder to another place and run this again; to open that bank later, put the folder back first"
    ))
}

/// Writes down what opens the bank again, for this user alone.
fn keep(machine: &Machine, containers: &[Value]) -> Result<(), String> {
    let mut record = describe(containers);
    let folder = folder(machine);
    let failed = |why: &str| format!("{}: {why}", folder.display());
    crate::board::state::private_dir(&folder).map_err(failed)?;
    // It makes files that only this user can read.
    let write = |name: &str, text: &str| {
        crate::cli::update::seams::write_atomic(&folder.join(name), text.as_bytes())
            .map_err(|why| failed(&why.to_string()))
    };
    let (user, password, proved) = password(containers)?;
    record.user = Some(user);
    // A run that was stopped after it stopped the bank has proved it before.
    let before = recorded(machine).filter(|earlier| {
        earlier.proved && (&earlier.bank, &earlier.state) == (&record.bank, &record.state)
    });
    record.proved = proved || before.is_some();
    record.backup = if machine.backed_up.get() {
        Backup::of(containers)
    } else {
        recorded(machine)
            .filter(|earlier| (&earlier.bank, &earlier.state) == (&record.bank, &record.state))
            .and_then(|earlier| earlier.backup)
            .filter(|backup| backup.still_holds(containers))
    };
    if proved || before.is_none() {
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
        write(kept_bank::PASSWORD, &lines)?;
    }
    // The record itself goes with the bank's programs.
    if let Ok(engine) = std::fs::read_to_string(crate::cli::update::engine::release_accepted()) {
        write(kept_bank::ENGINE, &engine)?;
    }
    write(kept_bank::READ_ME, &read_me(machine, &record))?;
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

/// How to open the bank again where its checkout still is.
fn way_back(record: &Record) -> String {
    if let Some(start) = &record.start {
        return format!("To use it again, run:\n  {start}\n");
    }
    let installer = if cfg!(windows) {
        "install.ps1"
    } else {
        "install.sh"
    };
    let Some(checkout) = record
        .checkout
        .as_ref()
        .filter(|checkout| checkout.join("ops").join(installer).is_file())
    else {
        return String::new();
    };
    let run = checkout.join("ops").join(installer).display().to_string();
    // An installer from before this command refuses a bank that nothing runs.
    let ours = env!("CARGO_PKG_VERSION");
    let knows = checkout_release_version(checkout)
        .ok()
        .flatten()
        .is_some_and(|version| version_key(&version) >= version_key(ours));
    if knows {
        return format!("To use it again, run the installer once more:\n  {run}\n");
    }
    let git = format!(
        "git -C {}",
        crate::cli::update::seams::quote(&checkout.display().to_string())
    );
    format!(
        "To use it again, run the installer of this version:\n  {git} fetch {REPOSITORY} tag v{ours}\n  {git} checkout v{ours}\n  {run}\n"
    )
}

fn read_me(machine: &Machine, record: &Record) -> String {
    let folder = folder(machine).display().to_string();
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
        keepers(record).0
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
    let (copy, install) = if cfg!(windows) {
        (
            format!("copy \"{folder}\\ops.env\" Pseudolife-MCP\\ops\\.env"),
            "Pseudolife-MCP\\ops\\install.ps1",
        )
    } else {
        (
            format!("cp '{folder}/ops.env' Pseudolife-MCP/ops/.env"),
            "Pseudolife-MCP/ops/install.sh",
        )
    };
    format!(
        "Your Pseudolife memory is still on this computer, in Docker volumes:\n\n{}{}\n{version}\
         The file ops.env in this folder holds the password of the bank. Only you\n\
         can read it. Keep it for as long as you keep the memory.\n{checked}\n\
         TO USE THE MEMORY AGAIN\n\n{}\
         If the folder that you installed from is gone:\n  \
         git clone {REPOSITORY}\n  {copy}\n  {install}\n\n\
         TO DELETE THE MEMORY FOR GOOD\n\n{first}  docker volume rm {}\n\n\
         Then delete this folder. Backups are files of their own, in\n{}.\n\n{prune}",
        volume(&record.bank, "the memories"),
        volume(&record.state, "the settings of the memory server"),
        way_back(record),
        names.join(" "),
        machine.data.join("backups").display(),
    )
}

/// The last words of a run that left a bank's memory here.
pub(super) fn farewell(machine: &Machine) -> Option<String> {
    let record = recorded(machine)?;
    record.bank.as_ref()?;
    let (keepers, _) = keepers(&record);
    let prune = if keepers.is_empty() {
        "\"docker volume prune -a\" would delete the memory, too.".to_owned()
    } else {
        let names = keepers.join(" ");
        format!(
            "There is no last backup, so the container {names} stays and runs on: it keeps \"docker volume prune -a\" from deleting the memory. To remove it: docker rm --force {names}"
        )
    };
    Some(format!(
        "Your memory is still on this computer.\n{}Everything about it, also how to delete it for good, is in\n  {}\nThat folder holds the bank's password. {prune}\n",
        way_back(&record),
        folder(machine).join(kept_bank::READ_ME).display()
    ))
}

/// The lines of a Docker list; none where Docker has nothing to say.
fn list(words: &[&str]) -> Vec<String> {
    match docker(words, None) {
        (0, said) => said
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// The network that Compose made for our project.
fn networks() -> Vec<String> {
    let filter = format!("label={PROJECT_LABEL}={PROJECT}");
    list(&[
        "network",
        "ls",
        "--filter",
        &filter,
        "--format",
        "{{.Name}}",
    ])
}

/// The images to remove, by name: those our containers ran while the name
/// still means the same image, and the ones our updates kept to go back to.
///
/// An image that another container than those in `going` uses stays.
fn images(record: &Record, going: &[String]) -> Vec<String> {
    // Without them nothing here could start the bank again.
    if record.start.is_some() {
        return Vec::new();
    }
    let mut found: Vec<String> = record
        .images
        .iter()
        .filter(|(name, id)| {
            let now = list(&["image", "inspect", "--format", "{{.Id}}", name]);
            now.first() == Some(id)
        })
        .map(|(name, _)| name.clone())
        .collect();
    if let Some(state) = &record.state {
        let scope = rollback_scope(PROJECT, state);
        found.extend(all_images().into_iter().filter(|image| {
            image.split_once(':').is_some_and(|(repository, tag)| {
                REPOSITORIES.contains(&repository) && automatic_rollback(tag, &scope)
            })
        }));
    }
    found.sort();
    found.dedup();
    found.retain(|image| {
        let filter = format!("ancestor={image}");
        list(&["ps", "--all", "--filter", &filter, "--format", "{{.Names}}"])
            .iter()
            .all(|user| going.contains(user))
    });
    found
}

fn all_images() -> Vec<String> {
    list(&["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"])
}

/// The volumes of downloaded models that can go, and those that nobody can
/// tell from memory.
fn models(record: Option<&Record>) -> (Vec<String>, Vec<String>) {
    let filter = format!("label={PROJECT_LABEL}={PROJECT}");
    let format = format!("{{{{.Name}}}}\t{{{{.Label \"{VOLUME_LABEL}\"}}}}");
    let named: Vec<String> = list(&["volume", "ls", "--filter", &filter, "--format", &format])
        .iter()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(name, volume)| MODELS.contains(volume) && *name == format!("{PROJECT}_{volume}"))
        .map(|(name, _)| name.to_owned())
        .collect();
    let Some(record) = record.filter(|record| record.bank.is_some() && record.state.is_some())
    else {
        return (Vec::new(), named);
    };
    named
        .into_iter()
        .partition(|name| !record.memory.contains(name) && !MEMORY.contains(&name.as_str()))
}

/// The only place in this program that removes a volume.
fn remove_models(record: Option<&Record>) -> Result<(), String> {
    for name in models(record).0 {
        let (code, said) = docker(&["volume", "rm", &name], None);
        if code != 0 {
            return Err(format!(
                "the volume {name} could not be removed ({}). It holds only downloaded models; see what uses it with: docker ps --all --filter volume={name}",
                last(&said)
            ));
        }
        crate::fault::point();
    }
    Ok(())
}

/// The containers that keep volumes in use: those that keep only this bank's,
/// and the others. One that cannot be looked at is among the others.
fn keepers(record: &Record) -> (Vec<String>, Vec<String>) {
    let filter = format!("label={KEEPER}");
    list(&["ps", "--all", "--filter", &filter, "--format", "{{.Names}}"])
        .into_iter()
        .partition(|name| {
            inspect(std::slice::from_ref(name)).is_ok_and(|found| {
                let kept: Vec<_> = found.iter().flat_map(volumes).collect();
                !kept.is_empty()
                    && kept
                        .iter()
                        .all(|(volume, _)| record.memory.contains(volume))
            })
        })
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
    for name in keepers(&record).0 {
        let (code, said) = docker(&["rm", "--force", &name], None);
        if code != 0 {
            return Err(format!(
                "Docker could not remove the container {name} ({})",
                last(&said)
            ));
        }
    }
    Ok(())
}

fn last(said: &str) -> &str {
    said.lines().last().unwrap_or_default().trim()
}

fn names(containers: &[Value]) -> Vec<String> {
    containers
        .iter()
        .map(|container| name(container).to_owned())
        .collect()
}

/// The containers that a backup or a restore of the containers `of` left when
/// it was stopped in the middle, by the label it gives them. While this
/// command holds the update's lock, neither can run.
fn helpers(of: &[String]) -> Vec<String> {
    let label = crate::cli::restore_cli::HELPER_LABEL;
    let filter = format!("label={label}");
    let format = format!("{{{{.Names}}}}\t{{{{.Label \"{label}\"}}}}");
    list(&["ps", "--all", "--filter", &filter, "--format", &format])
        .iter()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, daemon)| of.iter().any(|name| name == daemon))
        .map(|(name, _)| name.to_owned())
        .collect()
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

/// Our containers, looked at again.
fn ours_now() -> Result<Vec<Value>, String> {
    let found = programs(&containers()?.unwrap_or_default())?;
    match found
        .iter()
        .find_map(|container| foreign(container, theirs))
    {
        Some(why) => Err(why),
        None => Ok(found),
    }
}

fn remove_containers(machine: &Machine) -> Result<(), String> {
    let found = ours_now()?;
    if found.is_empty() {
        return Ok(());
    }
    keep(machine, &found).map_err(|why| {
        format!(
            "what opens the bank again could not be written down, so its containers stay ({why})"
        )
    })?;
    crate::fault::point();
    let mut names = names(&found);
    names.extend(helpers(&names));
    // Postgres gets the time to end by itself.
    for verb in [&["stop", "-t", "60"][..], &["rm"]] {
        let mut words = verb.to_vec();
        words.extend(names.iter().map(String::as_str));
        let (code, said) = docker(&words, None);
        if code != 0 {
            return Err(format!(
                "Docker could not {} the containers ({})",
                verb[0],
                last(&said)
            ));
        }
        crate::fault::point();
    }
    Ok(())
}

/// What there is of a bank here. `running`: our containers' names. Says
/// whether the records of its programs can go with them.
pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>, running: &[String]) -> bool {
    let mut record = recorded(machine);
    let found = match programs(running) {
        Ok(found) => found,
        Err(why) => {
            plan.refuse(format!(
                "Docker did not say what the memory bank's containers are ({why}). Run this again"
            ));
            return false;
        }
    };
    let running = names(&found);
    if !found.is_empty() {
        let foreign: Vec<_> = found
            .iter()
            .filter_map(|container| {
                let why = foreign(container, theirs)?;
                Some((name(container), why))
            })
            .collect();
        if !foreign.is_empty() {
            for (name, why) in foreign {
                plan.stays(GROUP, format!("the container {name} ({why})"));
            }
            return false;
        }
        let mut now = describe(&found);
        if let Some(why) = written_over(machine, record.as_ref(), &now) {
            plan.refuse(why);
        }
        plan.backup = postgres(&found).is_some();
        now.backup = record
            .filter(|earlier| (&earlier.bank, &earlier.state) == (&now.bank, &now.state))
            .and_then(|earlier| earlier.backup)
            .filter(|backup| backup.still_holds(&found));
        record = Some(now);
        plan.step(
            GROUP,
            format!("the container(s) {}", running.join(", ")),
            move || remove_containers(machine),
        );
    }
    if !networks().is_empty() {
        plan.step(GROUP, "their network", || {
            for name in networks() {
                let (code, said) = docker(&["network", "rm", &name], None);
                if code != 0 {
                    return Err(format!(
                        "the network {name} could not be removed ({})",
                        last(&said)
                    ));
                }
            }
            Ok(())
        });
    }
    // Only now: a bank that has to stay keeps its address.
    super::forwards::add(plan);
    let firewall = std::fs::read_to_string("/etc/ufw/ufw.conf").unwrap_or_default();
    if firewall.lines().any(|line| line.trim() == "ENABLED=yes") {
        plan.stays(
            "Network",
            "a firewall rule, if you let the installer add one (only root can see it). To find it: sudo ufw status numbered, the comment is 'pseudolife dream shim'; to remove it: sudo ufw delete <number>",
        );
    }
    let Some(record) = record else {
        let filter = format!("label={KEEPER}");
        for name in list(&["ps", "--all", "--filter", &filter, "--format", "{{.Names}}"]) {
            plan.stays(
                GROUP,
                format!(
                    "the container {name}: it keeps the memory safe from docker volume prune. To remove it: docker rm --force {name}"
                ),
            );
        }
        for name in models(None).1 {
            plan.stays(GROUP, unsure(&name));
        }
        // Its containers are gone, and nothing wrote down what they used.
        for name in list(&["volume", "ls", "--format", "{{.Name}}"]) {
            if MEMORY.contains(&name.as_str()) {
                plan.stays(
                    "Your memory",
                    format!("Docker volume {name} (by its name it holds a bank)"),
                );
            }
        }
        return true;
    };
    let mut users = running.to_vec();
    let helpers = helpers(&running);
    if !helpers.is_empty() {
        // A note, because one can appear until the lock is held, and the list
        // of what goes must not change by that.
        plan.notes.push(format!(
            "A backup that was stopped left the container(s) {}; they go with the bank's.",
            helpers.join(", ")
        ));
    }
    users.extend(helpers);
    let (keepers, others) = keepers(&record);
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
    let going = images(&record, &users);
    if !going.is_empty() {
        let record = record.clone();
        // No count: any container that ends before the second look changes it.
        plan.step(GROUP, "their images", move || {
            for image in images(&record, &[]) {
                // Without force: an image that something else uses stays.
                let _ = docker(&["image", "rm", &image], None);
            }
            Ok(())
        });
    }
    let others = all_images()
        .into_iter()
        .filter(|image| {
            !going.contains(image)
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
    let (models, unknown) = models(Some(&record));
    for name in unknown {
        plan.stays(GROUP, unsure(&name));
    }
    if !models.is_empty() {
        let record = record.clone();
        plan.step(
            GROUP,
            format!("the downloaded models (volume {})", models.join(", ")),
            move || remove_models(Some(&record)),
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
    let data = machine.data.display().to_string();
    !record.start.is_some_and(|start| start.contains(&data))
}

fn unsure(name: &str) -> String {
    format!(
        "the volume {name} (it should hold only downloaded models, but nobody can tell here which volumes hold your memory)"
    )
}

#[cfg(test)]
#[path = "stack_tests.rs"]
mod tests;
