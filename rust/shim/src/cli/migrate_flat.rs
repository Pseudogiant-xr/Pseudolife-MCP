//! Offline lossless migration; the daemon supplies the shared YAML plan.

use crate::pg::{Client, Dsn, Session};
use pseudolife_shared::FLAT_MAX_ENTRIES;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MARKER: &str = "flat_band_migration_v1";
const FINGERPRINT: &str =
    "SELECT id, md5((to_jsonb(e)-'band')::text) FROM public.entries e ORDER BY id";
const RETRY: &str = "bank migration committed but config finalization failed; keep the daemon stopped and retry migrate-flat --apply";
/// The Docker route as a user types it; the daemon's multi-band refusal
/// names the same command (`rust/daemon/src/config.rs`).
const DOCKER_COMMAND: &str =
    "pseudolife-mcp migrate-flat --docker --apply --external-recovery-verified";
/// The installers' and release Compose files' daemon container.
const DEFAULT_CONTAINER: &str = "pseudolife-mcp-daemon";
/// The account the daemon image runs as; it owns the state volume.
const DAEMON_ACCOUNT: &str = "10001:10001";
/// A long bank dump must not be cut short. An interrupt reaches the
/// migration through docker's signal proxy and `--init`; a timeout or a
/// killed client can leave it running, which the next run detects.
const DOCKER_TIMEOUT_SECONDS: u64 = 6 * 60 * 60;
const HELP: &str = "usage: pseudolife-mcp migrate-flat --apply --data-dir PATH --external-recovery-verified
       pseudolife-mcp migrate-flat --docker [--container NAME] [--image IMAGE] --apply --external-recovery-verified

Back up and flatten a stopped bank. Set PSEUDOLIFE_MCP_DATABASE_URL.
Do not edit config.yaml or let other programs edit it while this command runs.
Native execution also requires pseudolife-daemon and pg_dump on the bank host.
--docker runs it from the Docker host instead, in the daemon image (by default
the one matching this client), against the stopped daemon container (by
default pseudolife-mcp-daemon): its volumes, network and database URL. The
backup pair stays in that container's state volume; the command prints the
docker cp that copies it to this host.
--external-recovery-verified attests that you have rehearsed restoring
this exact bank AND config with your own tooling; no automatic restore exists.
";

fn emit(stdout: bool, text: &str) {
    let text = if cfg!(windows) {
        text.replace("\n", "\r\n")
    } else {
        text.into()
    };
    if stdout {
        let _ = std::io::stdout().lock().write_all(text.as_bytes());
    } else {
        let _ = std::io::stderr().lock().write_all(text.as_bytes());
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn quoted(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}
fn restore(pair: &Value) -> String {
    format!(
        "use your rehearsed external recovery tooling for this same bank AND config; bank dump {}; state archive {}; no automatic restore is available",
        quoted(pair["dump"].as_str().unwrap_or("<dump>")),
        quoted(pair["state"].as_str().unwrap_or("<archive>"))
    )
}

fn daemon() -> Result<PathBuf, String> {
    let name = if cfg!(windows) {
        "pseudolife-daemon.exe"
    } else {
        "pseudolife-daemon"
    };
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join(name)));
    if let Some(path) = sibling.filter(|p| p.is_file()) {
        return Ok(path);
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let path = dir.join(name);
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(daemon_unavailable())
}

fn daemon_unavailable() -> String {
    format!(
        "pseudolife-daemon is unavailable here; on a Docker install run `{DOCKER_COMMAND}` on the Docker host instead (it runs the migration in the daemon image), otherwise run migrate-flat --apply on the bank host with both native binaries installed; nothing changed"
    )
}

fn planner_command(daemon: &Path) -> Command {
    let mut command = Command::new(daemon);
    command.env_remove("PSEUDOLIFE_MCP_DATABASE_URL");
    command
}

fn plan(daemon: &Path, raw: &[u8], entries: i64) -> Result<Value, String> {
    let mut command = planner_command(daemon);
    command.args(["migrate-flat-config", &entries.to_string()]);
    run_planner(command, daemon, raw)
}

fn run_planner(mut command: Command, daemon: &Path, raw: &[u8]) -> Result<Value, String> {
    let mut child = command
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|_| "the native config planner could not start; install the matching daemon binary on the bank host; nothing changed")?;
    let mut input = child.stdin.take().expect("piped stdin");
    let bytes = raw.to_vec();
    let writer = std::thread::spawn(move || input.write_all(&bytes));
    let output = child
        .wait_with_output()
        .map_err(|_| "the native config planner did not finish; retry migrate-flat --apply")?;
    let written = writer.join();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(match stderr.trim().strip_prefix("migrate-flat refused:") {
            Some(reason) if !reason.trim().is_empty() => reason.trim().to_owned(),
            _ => format!(
                "the planner at {} does not support migrate-flat-config; install the matching daemon binary on the bank host; nothing changed",
                daemon.display()
            ),
        });
    }
    written
        .map_err(|_| "config planner input failed")?
        .map_err(|_| "config planner input failed")?;
    let result: Value = serde_json::from_slice(&output.stdout).map_err(
        |_| "the native config planner returned invalid JSON; install matching native binaries",
    )?;
    if result["capacity"].as_i64().is_none()
        || result["yaml"].as_str().is_none()
        || result["flat"].as_bool().is_none()
    {
        return Err("the native config planner returned an incomplete plan; install matching native binaries".into());
    }
    Ok(result)
}

/// A sibling daemon may predate the higher floor. Check its actual plan
/// before backup, and again when it renders a pending migration.
fn require_capacity(planned: &Value, entries: i64) -> Result<(), String> {
    let minimum = entries.max(FLAT_MAX_ENTRIES as i64);
    if planned["capacity"].as_i64().unwrap() < minimum {
        return Err(format!(
            "pseudolife-daemon planned fewer than {minimum} places; install the matching pseudolife-daemon beside this client on the bank host and retry migrate-flat --apply"
        ));
    }
    Ok(())
}

/// Older planners reported the recorded minimum even on a no-op. Ask if
/// the loaded flat layout fits today's default to distinguish a 0.35
/// preset from an explicit smaller band.
fn loaded_capacity(daemon: &Path, raw: &[u8], planned: &Value) -> Result<i64, String> {
    if let Some(size) = planned["flat_capacity"].as_i64() {
        return Ok(size);
    }
    let size = planned["capacity"].as_i64().unwrap();
    let default = FLAT_MAX_ENTRIES as i64;
    if size < default && plan(daemon, raw, default)?["flat"] == true {
        return Ok(default);
    }
    Ok(size)
}

fn read_config(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(
        |_| "config.yaml must be an existing regular file in --data-dir; nothing changed",
    )?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(
            "config.yaml must be an existing regular file in --data-dir; nothing changed".into(),
        );
    }
    fs::read(path).map_err(|_| {
        "config.yaml could not be read; check --data-dir and retry migrate-flat --apply".into()
    })
}

/// The marker of a permission refusal to write beside the config, which
/// `--docker` extends with the image's ownership repair.
const NOT_WRITABLE: &str = "is not writable by this account";

/// Why a file could not be written in `dir`, and its fix: a permission
/// refusal names the account; any other cause (a full or read-only file
/// system) is named as the OS reports it.
fn write_failure(dir: &Path, error: &std::io::Error) -> (String, &'static str) {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        (
            format!("{} {NOT_WRITABLE}", dir.display()),
            "make that directory writable by the account running migrate-flat",
        )
    } else {
        (
            format!("a file could not be created in {} ({error})", dir.display()),
            "fix that",
        )
    }
}

fn unreplaceable(dir: &Path, error: &std::io::Error) -> String {
    let (cause, fix) = write_failure(dir, error);
    format!(
        "{cause}, so config.yaml could not be replaced after the bank changed; nothing changed; {fix}, then retry"
    )
}

/// [`replace_config`] runs only after the bank changed, so first prove a
/// new file can be created beside the config (a state directory left
/// root-owned refuses only there).
fn require_replaceable(path: &Path) -> Result<(), String> {
    let probe = path.with_file_name(format!(
        ".migrate-flat.probe.{}",
        uuid::Uuid::new_v4().simple()
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(error) => Err(unreplaceable(path.parent().unwrap_or(path), &error)),
    }
}

/// The only way to the backup, which a run takes only once it will change
/// the bank: an already-flat bank or a recorded migration never probes,
/// and a config that could not be replaced afterwards stops it first.
/// `announce` says the backup is starting, right before it does.
fn back_up_if_replaceable<T>(
    path: &Path,
    announce: impl FnOnce(),
    backup: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    require_replaceable(path)?;
    announce();
    backup()
}

#[cfg(unix)]
fn require_config_owner(path: &Path, account: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.uid() == account) {
        Ok(())
    } else {
        Err("make sure the daemon account owns config.yaml, then retry as that account".into())
    }
}

fn replace_config(path: &Path, before: &[u8], bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_file_name(format!(
        ".migrate-flat.config.{}.part",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if fs::read(path)? != before {
            return Err(std::io::Error::other(
                "config.yaml changed during migration",
            ));
        }
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok::<(), std::io::Error>(())
    })();
    let _ = fs::remove_file(&temporary);
    result.map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            let (cause, fix) = write_failure(path.parent().unwrap_or(path), &error);
            format!("config replacement failed: {cause}; {fix}")
        }
        _ => format!("config replacement failed ({error})"),
    })
}

async fn fingerprint(client: &Client) -> Result<Vec<(i64, String)>, String> {
    let rows = client
        .query(FINGERPRINT, &[])
        .await
        .map_err(|_| "entry verification query failed; nothing committed")?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

fn entry_lock_error(code: Option<&tokio_postgres::error::SqlState>) -> &'static str {
    if code == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) {
        "entry lock unavailable; stop all bank writers and retry migrate-flat --apply"
    } else {
        "entry table lock failed; check database connectivity and permissions, then retry migrate-flat --apply"
    }
}

async fn begin_entry_lock(client: &Client) -> Result<(), String> {
    client.batch_execute("BEGIN; SET LOCAL lock_timeout='5s'; LOCK TABLE public.entries IN SHARE ROW EXCLUSIVE MODE")
        .await.map_err(|error| entry_lock_error(error.code()).to_owned())
}

async fn finish(
    client: &Client,
    daemon: &Path,
    path: &Path,
    marker: &mut Value,
) -> Result<(), String> {
    begin_entry_lock(client).await?;
    match finish_locked(client, daemon, path, marker).await {
        Ok(()) => client
            .batch_execute("COMMIT")
            .await
            .map_err(|_| "migration marker finalization failed".into()),
        Err(error) => {
            let _ = client.batch_execute("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn finish_locked(
    client: &Client,
    daemon: &Path,
    path: &Path,
    marker: &mut Value,
) -> Result<(), String> {
    let entries = require_flat_entries(client).await?;
    let raw = read_config(path)?;
    let current = hash(&raw);
    let original = marker["original_sha256"] == current;
    let replaced = marker["target_sha256"] == current;
    let recorded = marker["capacity"]
        .as_i64()
        .ok_or("migration marker capacity is invalid")?;
    let minimum = recorded.max(FLAT_MAX_ENTRIES as i64).max(entries);
    let planned = plan(daemon, &raw, recorded)?;
    require_capacity(&planned, entries)?;
    let rendered = planned["yaml"].as_str().unwrap().as_bytes();
    let target = hash(rendered);
    if original {
        let exact = marker["target_sha256"] == target && marker["capacity"] == planned["capacity"];
        let legacy = planned["legacy_sha256"].is_string()
            && planned["legacy_sha256"] == marker["target_sha256"]
            && planned["legacy_capacity"] == marker["capacity"];
        if !exact && !legacy {
            return Err(format!(
                "migration config no longer matches its committed plan; restore bank and config together: {}",
                restore(&marker["backup"])
            ));
        }
    } else if planned["flat"] != true {
        return Err(layout_error(minimum));
    }

    // A retry may see the old target, the upgraded target after a lost
    // COMMIT, or a sufficient flat layout with unrelated edits.
    let limit = if original || (replaced && recorded < minimum) || planned["flat_preset"] == true {
        if current != target {
            // Replacing an installed target creates a private file. A
            // retry as root must not take it away from the daemon account.
            #[cfg(unix)]
            if !original {
                require_config_owner(path, rustix::process::geteuid().as_raw())?;
            }
            replace_config(path, &raw, rendered)?;
        }
        marker["capacity"] = planned["capacity"].clone();
        marker["target_sha256"] = target.into();
        planned["capacity"].clone()
    } else {
        let size = loaded_capacity(daemon, &raw, &planned)?;
        if size < minimum {
            return Err(layout_error(minimum));
        }
        marker["capacity"] = minimum.into();
        marker["target_sha256"] = current.into();
        size.into()
    };
    if marker["target_sha256"] != hash(&read_config(path)?) {
        return Err(
            "config.yaml changed during migration; check the flat band before retrying".into(),
        );
    }
    marker["complete"] = Value::Bool(true);
    client
        .execute(
            "UPDATE public.meta SET value=$1::text::jsonb WHERE key=$2",
            &[&marker.to_string(), &MARKER],
        )
        .await
        .map_err(|_| "migration marker finalization failed")?;
    // The report shows today's count and actual limit. The durable record
    // keeps the migration count and the minimum required at startup.
    marker["entries"] = entries.into();
    marker["capacity"] = limit;
    Ok(())
}

fn layout_error(minimum: i64) -> String {
    format!(
        "config.yaml does not provide the migrated flat layout; configure memory.miras with preset: custom and a single balanced band named flat with max_entries >= {minimum}, then retry migrate-flat --apply"
    )
}

async fn require_flat_entries(client: &Client) -> Result<i64, String> {
    let row = client
        .query_one(
            "SELECT count(*), count(*) FILTER (WHERE band <> 'flat') FROM public.entries",
            &[],
        )
        .await
        .map_err(|_| "entry band verification failed")?;
    if row.get::<_, i64>(1) != 0 {
        return Err("the migrated bank contains entries outside the flat band; stop all writers and reconcile those entries into flat before retrying migrate-flat --apply".into());
    }
    Ok(row.get(0))
}

async fn locked(
    client: &Client,
    dsn: &str,
    daemon: &Path,
    data_dir: &Path,
    raw: &[u8],
) -> Result<Value, String> {
    let path = data_dir.join("config.yaml");
    if let Some(row) = client
        .query_opt(
            "SELECT value::text FROM public.meta WHERE key=$1",
            &[&MARKER],
        )
        .await
        .map_err(|_| "migration marker could not be read")?
    {
        let mut marker: Value = serde_json::from_str(&row.get::<_, String>(0))
            .map_err(|_| "migration marker is invalid; restore the backup pair before retrying")?;
        if marker["complete"] == true {
            let entries = require_flat_entries(client).await?;
            let recorded = marker["capacity"]
                .as_i64()
                .ok_or("migration marker capacity is invalid")?;
            let planned = plan(daemon, raw, recorded)?;
            if planned["flat"] != true {
                return Err(layout_error(recorded));
            }
            marker["entries"] = entries.into();
            marker["capacity"] = loaded_capacity(daemon, raw, &planned)?.into();
            marker["status"] = "unchanged".into();
        } else {
            if let Err(reason) = finish(client, daemon, &path, &mut marker).await {
                return Err(committed_error(&marker, &reason));
            }
            marker["status"] = "resumed".into();
        }
        return Ok(marker);
    }
    begin_entry_lock(client).await?;
    let rows = fingerprint(client).await?;
    let planned = plan(daemon, raw, rows.len() as i64)?;
    let nonflat: i64 = client
        .query_one(
            "SELECT count(*) FROM public.entries WHERE band <> 'flat'",
            &[],
        )
        .await
        .map_err(|_| "entry count query failed")?
        .get(0);
    if nonflat == 0 && planned["flat"] == true {
        client
            .batch_execute("ROLLBACK")
            .await
            .map_err(|_| "database connection failed")?;
        return Ok(
            json!({"status": "unchanged", "entries": rows.len(), "capacity": loaded_capacity(daemon, raw, &planned)?}),
        );
    }
    require_capacity(&planned, rows.len() as i64)?;
    let backup_dir = data_dir.to_owned();
    let backup_dsn = dsn.to_owned();
    let config_path = path.clone();
    let backup = tokio::task::spawn_blocking(move || {
        back_up_if_replaceable(
            &config_path,
            || emit(false, &format!("{BACKING_UP}\n")),
            || super::backup::migration_backup(&backup_dir, &backup_dsn),
        )
    })
    .await
    .map_err(|_| "backup worker did not finish; nothing changed")??;
    if read_config(&path)? != raw {
        return Err(
            "config.yaml changed during backup; nothing changed; retry migrate-flat --apply".into(),
        );
    }
    let mut marker = json!({"version": 1, "complete": false, "entries": rows.len(),
        "capacity": planned["capacity"], "original_sha256": hash(raw),
        "target_sha256": hash(planned["yaml"].as_str().unwrap().as_bytes()), "backup": backup});
    client
        .execute(
            "UPDATE public.entries SET band='flat' WHERE band <> 'flat'",
            &[],
        )
        .await
        .map_err(|_| "band update failed; migration rolled back")?;
    if fingerprint(client).await? != rows {
        return Err(format!(
            "entry verification failed; migration rolled back; restore backup if needed: {}",
            restore(&marker["backup"])
        ));
    }
    client
        .execute(
            "INSERT INTO public.meta (key,value) VALUES ($1,$2::text::jsonb)",
            &[&MARKER, &marker.to_string()],
        )
        .await
        .map_err(|_| "migration marker could not be saved; migration rolled back")?;
    client.batch_execute("INSERT INTO public.meta (key,value) VALUES ('writer_lease_epoch','1'::jsonb) ON CONFLICT (key) DO UPDATE SET value=to_jsonb(COALESCE(CASE WHEN jsonb_typeof(meta.value)='number' THEN (meta.value #>> '{}')::numeric::bigint END,0)+1)").await.map_err(|_| "writer epoch could not be advanced; migration rolled back")?;
    client.batch_execute("COMMIT").await.map_err(|_| format!("migration COMMIT answer was lost; keep the daemon stopped and retry migrate-flat --apply to reconcile; restore bank and config together if needed: {}", restore(&marker["backup"])))?;
    if let Err(reason) = finish(client, daemon, &path, &mut marker).await {
        return Err(committed_error(&marker, &reason));
    }
    marker["status"] = "migrated".into();
    Ok(marker)
}

fn committed_error(marker: &Value, reason: &str) -> String {
    let reason = reason.replace("; nothing changed", "");
    format!(
        "{RETRY}: {reason}; restore bank and config together only as a last resort: {}",
        restore(&marker["backup"])
    )
}

async fn migrate(
    dsn_text: &str,
    daemon: &Path,
    data_dir: &Path,
    raw: &[u8],
) -> Result<Value, String> {
    let dsn = Dsn::parse(dsn_text).map_err(|e| e.to_string())?;
    let session = Session::open(&dsn).await.map_err(|e| e.to_string())?;
    let client = session.client();
    let held: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended('pseudolife-bank-writer',0))",
            &[],
        )
        .await
        .map_err(|_| "bank writer lock query failed")?
        .get(0);
    if !held {
        return Err("the bank writer is running; stop the daemon and retry migrate-flat --apply; nothing changed".into());
    }
    let result = locked(client, dsn_text, daemon, data_dir, raw).await;
    let _ = client.batch_execute("ROLLBACK").await;
    let _ = session.close().await;
    result
}

/// The arguments `run` accepts; `None` from [`parse`] is a usage refusal.
#[derive(Debug, Default, PartialEq)]
struct Arguments {
    help: bool,
    apply: bool,
    external_recovery: bool,
    data_dir: Option<PathBuf>,
    docker: bool,
    container: Option<String>,
    image: Option<String>,
}

fn parse(arguments: &[OsString]) -> Option<Arguments> {
    let mut parsed = Arguments::default();
    let mut args = arguments.iter();
    // A name, never a flag: the value lands in docker's own argv.
    fn text<'a>(args: &mut impl Iterator<Item = &'a OsString>) -> Option<String> {
        args.next()
            .and_then(|v| v.to_str())
            .filter(|v| !v.is_empty() && !v.starts_with('-'))
            .map(str::to_owned)
    }
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--apply") => parsed.apply = true,
            Some("--external-recovery-verified") => parsed.external_recovery = true,
            Some("--data-dir") => parsed.data_dir = args.next().map(PathBuf::from),
            Some("--docker") => parsed.docker = true,
            Some("--container") => parsed.container = Some(text(&mut args)?),
            Some("--image") => parsed.image = Some(text(&mut args)?),
            Some("--help" | "-h") => parsed.help = true,
            _ => return None,
        }
    }
    Some(parsed)
}

fn report(result: &Value) -> String {
    let mut text = format!(
        "flat migration: {}; entries={}; capacity={}\n",
        result["status"].as_str().unwrap(),
        result["entries"],
        result["capacity"]
    );
    if result["entries"].as_i64().unwrap() >= result["capacity"].as_i64().unwrap() {
        text.push_str("The bank is full and each new note deletes an old one. In config.yaml, set memory.miras.preset to custom and memory.miras.bands to a list with one balanced band named flat. Set max_entries above the note count before starting the server.\n");
    }
    text
}

pub(super) fn run(arguments: Vec<OsString>) -> u8 {
    let Some(arguments) = parse(&arguments) else {
        emit(
            false,
            "migrate-flat refused: use --apply --data-dir PATH, or --docker on a Docker install (migrate-flat --help)\n",
        );
        return 2;
    };
    if arguments.help {
        emit(true, HELP);
        return 0;
    }
    if arguments.docker || arguments.container.is_some() || arguments.image.is_some() {
        return run_docker(&arguments, &mut DockerHost::real());
    }
    let Arguments {
        apply,
        external_recovery,
        data_dir,
        ..
    } = arguments;
    let result: Result<Value, String> = (|| {
        if !apply {
            return Err("no changes made; stop the daemon and pass --apply".into());
        }
        let data_dir = data_dir.ok_or("--data-dir is required")?;
        if !external_recovery {
            return Err(UNVERIFIED_RECOVERY.into());
        }
        let dsn = std::env::var("PSEUDOLIFE_MCP_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or("set PSEUDOLIFE_MCP_DATABASE_URL to the stopped bank and retry")?;
        emit(false, &format!("{RECOVERY_WARNING}\n"));
        let data_dir =
            fs::canonicalize(data_dir).map_err(|_| "--data-dir is unavailable; nothing changed")?;
        #[cfg(windows)]
        let data_dir = {
            let text = data_dir.to_string_lossy();
            PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
        };
        if let Some(override_path) =
            std::env::var_os("PSEUDOLIFE_MCP_CONFIG").filter(|p| !p.is_empty())
        {
            let matches = fs::canonicalize(override_path)
                .ok()
                .zip(fs::canonicalize(data_dir.join("config.yaml")).ok())
                .is_some_and(|(actual, expected)| actual == expected);
            if !matches {
                return Err("PSEUDOLIFE_MCP_CONFIG does not resolve to --data-dir/config.yaml; nothing changed; use a matching configuration path before retrying".into());
            }
        }
        let raw = read_config(&data_dir.join("config.yaml"))?;
        let daemon = daemon()?;
        plan(&daemon, &raw, 0)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "migration runtime could not start")?;
        runtime.block_on(migrate(&dsn, &daemon, &data_dir, &raw))
    })();
    match result {
        Ok(result) => {
            emit(true, &report(&result));
            if result.get("backup").is_some() {
                emit(
                    true,
                    &format!(
                        "bank dump: {}\n",
                        result["backup"]["dump"].as_str().unwrap()
                    ),
                );
                emit(
                    true,
                    &format!(
                        "state archive: {}\n",
                        result["backup"]["state"].as_str().unwrap()
                    ),
                );
                emit(
                    true,
                    &format!(
                        "restore bank and config together: {}\n",
                        restore(&result["backup"])
                    ),
                );
            }
            0
        }
        Err(reason) => {
            emit(false, &format!("migrate-flat refused: {reason}\n"));
            1
        }
    }
}

/// The one line a run prints between its recovery warning and its report,
/// so the long silence of a large bank's dump does not read as a hang
/// (#2116; through `--docker` it arrives as it is printed).
const BACKING_UP: &str = "backing up the bank (pg_dump) and its state before migrating; on a large bank this can take a long time...";
const UNVERIFIED_RECOVERY: &str = "a paired restore for an explicit DSN is not available yet; nothing changed; rehearse restoring this exact bank AND config with your own tooling, then pass --external-recovery-verified";
const RECOVERY_WARNING: &str = "WARNING: external recovery acknowledged for this bank AND config; use your rehearsed tooling to restore the backup pair; no automatic restore is available.";

type Environment = super::update::seams::Environment;
type Sink<'s> = super::update::seams::StderrSink<'s>;
type Runner<'a> =
    dyn FnMut(&[String], Option<&Environment>, u64, Option<&mut Sink<'_>>) -> (i32, String) + 'a;

/// What `--docker` needs from the host, so tests run it without Docker.
struct DockerHost<'a> {
    /// The docker CLI found on PATH.
    docker: Option<String>,
    /// This process's environment, which the docker CLI keeps.
    environment: Environment,
    /// argv, the child's whole environment (None: this process's), timeout
    /// and an optional sink that sees its stderr as it arrives; returns the
    /// exit code and the captured stdout, or stderr on failure.
    run: Box<Runner<'a>>,
    /// Where the host's own progress and the migration's live lines go.
    echo: Box<dyn FnMut(&str) + Send + 'a>,
}

impl DockerHost<'static> {
    fn real() -> Self {
        DockerHost {
            docker: crate::cli::program_lookup::find_program_path("docker")
                .map(|path| path.to_string_lossy().into_owned()),
            environment: std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
            run: Box::new(|argv, env, timeout, sink| match sink {
                Some(sink) => super::update::seams::run_cli_tee_stderr(argv, env, timeout, sink),
                None => super::update::seams::run_cli(argv, env, timeout, false),
            }),
            echo: Box::new(|text| emit(false, text)),
        }
    }
}

/// The migration's stderr as it arrives, a line at a time: docker's image
/// pull is shown at once; the migration's own recovery warning is dropped,
/// because the host printed it before the run; and nothing is shown from
/// its first refusal or `docker:` error on, because the final message
/// repeats the refusal and replaces docker's advice with its own.
struct LiveStderr<E: FnMut(&str)> {
    pending: Vec<u8>,
    held: bool,
    echo: E,
}

impl<E: FnMut(&str)> LiveStderr<E> {
    fn new(echo: E) -> Self {
        LiveStderr {
            pending: Vec::new(),
            held: false,
            echo,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            self.line(&line);
        }
    }

    /// A last line the run ended without a newline.
    fn finish(&mut self) {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(&line);
        }
    }

    fn line(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end_matches(['\n', '\r']);
        if text.contains("migrate-flat refused:") || text.trim_start().starts_with("docker: ") {
            self.held = true;
        }
        if self.held || text.starts_with("WARNING: external recovery acknowledged") {
            return;
        }
        (self.echo)(&format!("{text}\n"));
    }
}

fn last_line(text: &str) -> &str {
    text.trim().lines().last().unwrap_or("no output").trim()
}

/// The `docker:` error line of a failed `docker run`, which docker follows
/// with a usage hint rather than the cause.
fn docker_error(text: &str) -> &str {
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .find_map(|line| line.strip_prefix("docker: "))
        .or_else(|| lines().rfind(|line| !line.contains("docker run --help")))
        .unwrap_or("no output")
}

/// The directory of the backup pair a migration's output names, as the
/// success report (`bank dump: PATH`) and the recovery text (`bank dump
/// PATH;`) both print it.
fn backup_directory(text: &str) -> Option<String> {
    let start = text.find("bank dump")? + "bank dump".len();
    let rest = text[start..].trim_start_matches([':', ' ']);
    // `quoted` wraps a path with a space or quote in single quotes.
    let path = match rest.strip_prefix('\'') {
        Some(inner) => inner.split('\'').next()?,
        None => rest.split(|c: char| c == ';' || c.is_whitespace()).next()?,
    };
    let (directory, _) = path.rsplit_once('/')?;
    (!directory.is_empty()).then(|| directory.to_owned())
}

/// How a state directory left to root (an older root-run daemon's) goes to
/// the daemon account. The image's entrypoint does it at every start, but
/// only under `PSEUDOLIFE_ENTRYPOINT_STATE_DIRS` (`ops/provision-daemon-models.sh`).
fn ownership_repair(
    env: &std::collections::BTreeMap<&str, &str>,
    data_dir: &str,
    container: &str,
    image: &str,
) -> String {
    let dirs = env
        .get("PSEUDOLIFE_ENTRYPOINT_STATE_DIRS")
        .copied()
        .unwrap_or("/data /models");
    let data = data_dir.trim_end_matches('/');
    let covered = dirs.split_whitespace().any(|dir| {
        let dir = dir.trim_end_matches('/');
        data == dir || data.starts_with(&format!("{dir}/"))
    });
    if covered {
        format!(
            "on this Docker install, starting the Rust daemon's container once gives that state to the daemon account: `docker start {container}`, then `docker stop {container}` once it is up or refusing, then retry\n"
        )
    } else {
        // The entrypoint's own transfer: root-owned entries only, never
        // into another mount, never through a symbolic link.
        format!(
            "on this Docker install, the image's entrypoint gives root-owned state to the daemon account only under {dirs}, not {data_dir}; give it that directory's root-owned files once with `docker run --rm --user 0:0 --volumes-from {} --entrypoint find {} {} -xdev -uid 0 -exec chown -h {DAEMON_ACCOUNT} '{{}}' +`, then retry\n",
            quoted(container),
            quoted(image),
            quoted(data_dir),
        )
    }
}

fn run_docker(arguments: &Arguments, host: &mut DockerHost) -> u8 {
    match docker_migrate(arguments, host) {
        Ok(text) => {
            emit(true, &text);
            0
        }
        Err(text) => {
            emit(false, &text);
            1
        }
    }
}

/// `docker run` of this same command in the daemon image, against the
/// stopped daemon container's volumes, network and database URL. Returns
/// the text for stdout, or the whole refusal for stderr.
fn docker_migrate(arguments: &Arguments, host: &mut DockerHost) -> Result<String, String> {
    let refuse = |reason: String| format!("migrate-flat refused: {reason}\n");
    if arguments.data_dir.is_some() {
        return Err(refuse("--docker migrates the daemon container's own data directory, so it takes no --data-dir; drop --data-dir and retry; nothing changed".into()));
    }
    if !arguments.apply {
        return Err(refuse(
            "no changes made; stop the daemon container and pass --apply".into(),
        ));
    }
    if !arguments.external_recovery {
        return Err(refuse(UNVERIFIED_RECOVERY.into()));
    }
    let docker = host.docker.clone().ok_or_else(|| {
        refuse("docker is not on PATH; run --docker on the host whose Docker runs the daemon container; nothing changed".into())
    })?;
    let container = arguments.container.as_deref().unwrap_or(DEFAULT_CONTAINER);
    let helper = format!("{container}-migrate-flat");
    // The command to run again, with this run's own overrides.
    let mut outer = String::from("pseudolife-mcp migrate-flat --docker");
    for (flag, value) in [
        ("--container", &arguments.container),
        ("--image", &arguments.image),
    ] {
        if let Some(value) = value {
            outer.push_str(&format!(" {flag} {}", quoted(value)));
        }
    }
    outer.push_str(" --apply --external-recovery-verified");
    let command = |words: &[&str]| -> Vec<String> {
        std::iter::once(docker.as_str())
            .chain(words.iter().copied())
            .map(str::to_owned)
            .collect()
    };
    let (code, out) = (host.run)(
        &command(&["container", "inspect", container]),
        None,
        60,
        None,
    );
    if code != 0 {
        // A missing container and a daemon docker cannot reach fail alike;
        // the server's version tells them apart whatever docker words them.
        let (code, _) = (host.run)(
            &command(&["version", "--format", "{{.Server.Version}}"]),
            None,
            60,
            None,
        );
        return Err(refuse(if code != 0 {
            "Docker is not answering here (`docker info` shows why); start Docker, or run this as a user allowed to use it, then retry; nothing changed".to_owned()
        } else {
            format!(
                "Docker has no container named {container}; pass --container with the daemon container's name (docker ps -a lists it); nothing changed"
            )
        }));
    }
    let inspected = serde_json::from_str::<Value>(&out)
        .ok()
        .and_then(|value| value.get(0).cloned())
        .ok_or_else(|| {
            refuse(format!(
                "docker container inspect {container} described no container; nothing changed"
            ))
        })?;
    let state = &inspected["State"];
    if state["Running"] == true || state["Restarting"] == true {
        return Err(refuse(format!(
            "the daemon container {container} is running; stop it with `docker stop {container}` (it then stays stopped) and retry; nothing changed"
        )));
    }
    let env: std::collections::BTreeMap<&str, &str> = inspected["Config"]["Env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str()?.split_once('='))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    env.get("PSEUDOLIFE_MCP_DATABASE_URL").ok_or_else(|| {
        refuse(format!(
            "the container {container} sets no PSEUDOLIFE_MCP_DATABASE_URL, so its bank cannot be found; pass --container with the daemon container's name; nothing changed"
        ))
    })?;
    let data_dir = env
        .get("PSEUDOLIFE_MCP_DATA_DIR")
        .copied()
        .unwrap_or("/data");
    // The migration replaces the config by renaming a new file over it,
    // which a file mounted on its own refuses only after the bank changed.
    let config = env
        .get("PSEUDOLIFE_MCP_CONFIG")
        .map(|path| (*path).to_owned())
        .unwrap_or_else(|| format!("{}/config.yaml", data_dir.trim_end_matches('/')));
    if let Some(mount) = inspected["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|mount| mount["Destination"].as_str() == Some(config.as_str()))
    {
        return Err(refuse(format!(
            "the container {container} mounts its config file {config} on its own (from {}), which the migration cannot replace; nothing changed; mount the directory that holds it instead, or copy the file into the state volume, then retry",
            mount["Source"].as_str().unwrap_or("a separate mount")
        )));
    }
    // A migration this command started earlier and its client lost (a
    // timeout, a killed or Windows client) may still be running in it.
    let (code, out) = (host.run)(&command(&["container", "inspect", &helper]), None, 60, None);
    if code == 0 {
        let status = serde_json::from_str::<Value>(&out)
            .ok()
            .and_then(|value| value[0]["State"]["Status"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        // `docker wait` on a container that never started never returns.
        return Err(refuse(
            if ["created", "exited", "dead"].contains(&status.as_str()) {
                format!(
                    "the migration container {helper} already exists ({status}) but is not running; remove it with `docker rm {helper}` (the next run finishes an interrupted migration), then retry; nothing changed"
                )
            } else {
                format!(
                    "the migration container {helper} already exists ({status}), so an earlier migration may still be running in it; wait for it (`docker wait {helper}`) or stop it (`docker stop {helper}`; the next run finishes an interrupted migration), then retry; nothing changed"
                )
            },
        ));
    }
    let image = arguments.image.clone().unwrap_or_else(|| {
        format!(
            "{}:{}",
            super::update::release::RUST_IMAGE,
            env!("CARGO_PKG_VERSION")
        )
    });
    let source = inspected["Id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(container);
    let mut argv: Vec<String> = command(&["run", "--rm", "--init"]);
    argv.extend(["--name".into(), helper.clone()]);
    // By ID: a container recreated under the same name since the inspect
    // fails the run rather than lending its volumes to the old bank's URL.
    argv.extend(["--volumes-from".into(), source.to_owned()]);
    let mode = inspected["HostConfig"]["NetworkMode"]
        .as_str()
        .filter(|mode| !mode.is_empty())
        .unwrap_or("default");
    argv.extend(["--network".into(), mode.to_owned()]);
    // A container on more than one user network: the bank may be on any.
    if !["default", "bridge", "host", "none"].contains(&mode) && !mode.starts_with("container:") {
        for name in inspected["NetworkSettings"]["Networks"]
            .as_object()
            .into_iter()
            .flat_map(|networks| networks.keys())
            .filter(|name| name.as_str() != mode)
        {
            argv.extend(["--network".into(), name.clone()]);
        }
    }
    // The daemon's own account, no capabilities: nothing changes ownership.
    for (flag, value) in [
        ("--user", DAEMON_ACCOUNT),
        ("--cap-drop", "ALL"),
        ("--security-opt", "no-new-privileges:true"),
        ("--env", "HOME=/"),
    ] {
        argv.extend([flag.to_owned(), value.to_owned()]);
    }
    // Values the docker CLI reads from its own environment: a password in
    // the database URL never reaches a command line. Every spelling of the
    // host's own goes first, because Windows matches names in any case.
    let mut environment = host.environment.clone();
    for name in ["PSEUDOLIFE_MCP_DATABASE_URL", "PSEUDOLIFE_MCP_CONFIG"] {
        environment.retain(|key, _| !key.eq_ignore_ascii_case(name));
        if let Some(value) = env.get(name) {
            argv.extend(["--env".into(), name.to_owned()]);
            environment.insert(name.to_owned(), (*value).to_owned());
        }
    }
    argv.extend([
        "--entrypoint".into(),
        "pseudolife-mcp".into(),
        image.clone(),
    ]);
    argv.extend(
        [
            "migrate-flat",
            "--apply",
            "--data-dir",
            data_dir,
            "--external-recovery-verified",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    (host.echo)(&format!("{RECOVERY_WARNING}\n"));
    (host.echo)(&format!(
        "running the migration in {image} against {container}'s volumes; its progress and docker's own output show here as they come, and its report when it ends...\n"
    ));
    let mut live = LiveStderr::new(&mut host.echo);
    let (code, out) = (host.run)(
        &argv,
        Some(&environment),
        DOCKER_TIMEOUT_SECONDS,
        Some(&mut |bytes: &[u8]| live.feed(bytes)),
    );
    live.finish();
    // Where the backup pair is, from the host, and the command to repeat.
    let recovery = |text: &str| {
        let mut note = String::new();
        if let Some(directory) = backup_directory(text) {
            note.push_str(&format!(
                "the backup pair is in {container}'s state volume; copy it to this host with: docker cp {} .\n",
                quoted(&format!("{container}:{directory}"))
            ));
        }
        note
    };
    if code != 0 {
        let detail = out
            .lines()
            .filter(|line| !line.starts_with("WARNING: external recovery acknowledged"))
            .collect::<Vec<_>>()
            .join("\n");
        // An image pull prints its progress before the migration's words.
        if let Some(start) = detail.find("migrate-flat refused:") {
            let inner = detail[start..].trim();
            let mut text = format!("{inner}\n{}", recovery(inner));
            if inner.contains(NOT_WRITABLE) {
                text.push_str(&ownership_repair(&env, data_dir, container, &image));
            }
            if inner.contains("migrate-flat --apply") {
                text.push_str(&format!(
                    "on this Docker install, `migrate-flat --apply` above means `{outer}`\n"
                ));
            }
            return Err(text);
        }
        if matches!(code, 125..=127) {
            // docker's own advice for a name in use is to remove the
            // container, which here may hold a live migration.
            let advice = if detail.contains(&helper) {
                format!(
                    "another migration started in {helper} meanwhile: wait for it with `docker wait {helper}` rather than removing it, then retry"
                )
            } else {
                format!(
                    "if {image} could not be found or pulled, pass --image with a daemon image this host has (`docker images` lists them) or sign in to its registry with `docker login`; otherwise fix that; then retry"
                )
            };
            return Err(refuse(format!(
                "docker could not start the migration (exit {code}: {}); nothing changed; {advice}",
                docker_error(&detail)
            )));
        }
        return Err(format!(
            "{}{}",
            refuse(format!(
                "the migration in {image} ended without finishing (exit {code}: {}); if `docker ps` lists {helper}, it is still running: wait for it or stop it with `docker stop {helper}`; then, with {container} still stopped, run `{outer}` again to finish it",
                last_line(&detail)
            )),
            recovery(&detail)
        ));
    }
    let mut text = out.trim_end().to_owned();
    text.push('\n');
    text.push_str(&recovery(&out));
    text.push_str(&format!(
        "next: start the daemon again with `docker start {container}`; a retired Python daemon then moves to the Rust daemon with `pseudolife-mcp update`\n"
    ));
    Ok(text)
}

#[cfg(test)]
mod docker_tests {
    use super::*;
    use std::cell::RefCell;

    const DSN: &str = "postgresql://pseudolife:fixture-secret@pseudolife-pg:5432/pseudolife_memory";
    const ID: &str = "4f1c0ffee0ddba11";
    /// What the runner returns for `docker container inspect` of a name
    /// Docker does not know: docker's stderr, as its stdout is only `[]`.
    const ABSENT: (i32, &str) = (1, "Error response from daemon: No such container: x\n");

    fn inspect(state: Value, env: &[&str], network: &str) -> String {
        json!([{
            "Id": ID,
            "State": state,
            "Config": {"Env": env},
            "HostConfig": {"NetworkMode": network},
            "NetworkSettings": {"Networks": {network: {}}},
            "Mounts": [
                {"Type": "volume", "Source": "/var/lib/docker/volumes/state/_data", "Destination": "/data"},
            ],
        }])
        .to_string()
    }

    fn stopped() -> Value {
        json!({"Status": "exited", "Running": false, "Restarting": false})
    }

    fn daemon_env() -> Vec<&'static str> {
        vec![
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://pseudolife:fixture-secret@pseudolife-pg:5432/pseudolife_memory",
            "PSEUDOLIFE_MCP_DATA_DIR=/data",
            "PSEUDOLIFE_MCP_TOKEN=fixture-bearer",
        ]
    }

    fn arguments(extra: &[&str]) -> Arguments {
        let mut argv: Vec<OsString> = vec!["--docker".into()];
        argv.extend(extra.iter().map(OsString::from));
        parse(&argv).expect("parses")
    }

    fn full() -> Arguments {
        arguments(&["--apply", "--external-recovery-verified"])
    }

    type Call = (Vec<String>, Option<Environment>, u64);

    /// A host whose docker answers `replies` in turn and records each call.
    fn host<'a>(calls: &'a RefCell<Vec<Call>>, replies: Vec<(i32, String)>) -> DockerHost<'a> {
        let replies = RefCell::new(replies.into_iter());
        DockerHost {
            docker: Some("docker".into()),
            environment: Environment::from([
                ("PATH".to_owned(), "/host/bin".to_owned()),
                (
                    "PSEUDOLIFE_MCP_CONFIG".to_owned(),
                    "/host/config.yaml".to_owned(),
                ),
                // Windows hands a child either spelling as the same name.
                (
                    "pseudolife_mcp_database_url".to_owned(),
                    "postgresql://host-bank".to_owned(),
                ),
                ("PSEUDOLIFE_MCP_TOKEN".to_owned(), "host-bearer".to_owned()),
            ]),
            run: Box::new(move |argv, env, timeout, sink| {
                calls
                    .borrow_mut()
                    .push((argv.to_vec(), env.cloned(), timeout));
                let reply = replies
                    .borrow_mut()
                    .next()
                    .expect("an unexpected docker call");
                // A failed run's reply is its stderr, which a sink sees.
                if let Some(sink) = sink.filter(|_| reply.0 != 0) {
                    sink(reply.1.as_bytes());
                }
                reply
            }),
            echo: Box::new(|_| {}),
        }
    }

    fn no_docker_calls() -> DockerHost<'static> {
        DockerHost {
            docker: Some("docker".into()),
            environment: Environment::new(),
            run: Box::new(|argv, _, _, _| panic!("docker was called: {argv:?}")),
            echo: Box::new(|text| panic!("printed before any docker call: {text}")),
        }
    }

    /// Inspect of the stopped daemon, no earlier migration container, then
    /// the run's own reply.
    fn to_the_run(reply: (i32, String)) -> Vec<(i32, String)> {
        vec![
            (
                0,
                inspect(stopped(), &daemon_env(), "pseudolife-mcp_default"),
            ),
            (ABSENT.0, ABSENT.1.into()),
            reply,
        ]
    }

    #[test]
    fn the_route_this_refusal_names_is_the_daemons() {
        // rust/daemon/src/config.rs::retired_band_refusal names this exact
        // command (its test pins the same literal).
        assert_eq!(
            DOCKER_COMMAND,
            "pseudolife-mcp migrate-flat --docker --apply --external-recovery-verified"
        );
        assert!(daemon_unavailable().contains(&format!("`{DOCKER_COMMAND}`")));
        assert!(daemon_unavailable().ends_with("nothing changed"));
    }

    #[test]
    fn the_docker_flags_are_accepted_and_refuse_before_docker_without_apply() {
        // Before #2099 `--docker` was an unknown argument (exit 2).
        assert_eq!(run(vec!["--docker".into()]), 1);
        assert_eq!(run(vec!["--docker".into(), "--help".into()]), 0);
        assert!(HELP.contains("--docker [--container NAME] [--image IMAGE]"));
        assert_eq!(
            parse(&["--container".into(), "mine".into()])
                .unwrap()
                .container
                .as_deref(),
            Some("mine")
        );
        // A value that is a flag would become one of docker's own.
        for argv in [
            vec!["--container"],
            vec!["--image"],
            vec!["--unknown"],
            vec!["--image", "--privileged"],
            vec!["--container", "-v"],
        ] {
            let argv: Vec<OsString> = argv.into_iter().map(OsString::from).collect();
            assert_eq!(parse(&argv), None, "{argv:?}");
        }
    }

    #[test]
    fn refusals_before_any_docker_call() {
        for (args, expected) in [
            (arguments(&["--external-recovery-verified"]), "pass --apply"),
            (arguments(&["--apply"]), "pass --external-recovery-verified"),
            (
                arguments(&[
                    "--apply",
                    "--external-recovery-verified",
                    "--data-dir",
                    "/x",
                ]),
                "takes no --data-dir",
            ),
        ] {
            let error = docker_migrate(&args, &mut no_docker_calls()).unwrap_err();
            assert!(error.starts_with("migrate-flat refused: "), "{error}");
            assert!(error.contains(expected), "{error}");
            assert!(
                error.contains("nothing changed") || error.contains("no changes made"),
                "{error}"
            );
        }
        let mut missing = no_docker_calls();
        missing.docker = None;
        let error = docker_migrate(&full(), &mut missing).unwrap_err();
        assert!(error.contains("docker is not on PATH"), "{error}");
        assert!(error.contains("nothing changed"), "{error}");
    }

    #[test]
    fn runs_the_migration_in_the_daemon_image_against_the_stopped_container() {
        let calls = RefCell::new(Vec::new());
        let stdout = "flat migration: migrated; entries=3; capacity=10000\n\
            bank dump: /data/backups/migrate-flat-abc/pseudolife_lite_memory-1.sql.gz\n\
            state archive: /data/backups/migrate-flat-abc/pseudolife_lite_state-1.tar.gz\n\
            restore bank and config together: use your rehearsed external recovery tooling\n";
        let mut host = host(&calls, to_the_run((0, stdout.into())));
        let text = docker_migrate(&full(), &mut host).unwrap();
        let calls = calls.take();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].0,
            ["docker", "container", "inspect", "pseudolife-mcp-daemon"]
        );
        assert!(calls[0].1.is_none());
        assert_eq!(
            calls[1].0,
            [
                "docker",
                "container",
                "inspect",
                "pseudolife-mcp-daemon-migrate-flat"
            ]
        );
        let (argv, env, timeout) = &calls[2];
        let image = format!(
            "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:{}",
            env!("CARGO_PKG_VERSION")
        );
        let expected: Vec<String> = [
            "docker",
            "run",
            "--rm",
            "--init",
            "--name",
            "pseudolife-mcp-daemon-migrate-flat",
            "--volumes-from",
            ID,
            "--network",
            "pseudolife-mcp_default",
            "--user",
            "10001:10001",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges:true",
            "--env",
            "HOME=/",
            "--env",
            "PSEUDOLIFE_MCP_DATABASE_URL",
            "--entrypoint",
            "pseudolife-mcp",
            &image,
            "migrate-flat",
            "--apply",
            "--data-dir",
            "/data",
            "--external-recovery-verified",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(argv, &expected);
        assert_eq!(*timeout, DOCKER_TIMEOUT_SECONDS);
        // The password and the bearer never reach a command line; the URL
        // reaches docker through its environment, the bearer not at all.
        assert!(
            argv.iter()
                .all(|a| !a.contains("fixture-secret") && !a.contains("fixture-bearer"))
        );
        let env = env.as_ref().expect("an explicit environment");
        assert_eq!(env["PSEUDOLIFE_MCP_DATABASE_URL"], DSN);
        // No other spelling of the host's own URL survives to override it.
        assert_eq!(
            env.keys()
                .filter(|key| key.eq_ignore_ascii_case("PSEUDOLIFE_MCP_DATABASE_URL"))
                .count(),
            1,
            "{env:?}"
        );
        assert_eq!(
            env["PATH"], "/host/bin",
            "the docker CLI keeps this host's environment"
        );
        // The host's own config path is not the container's: not forwarded.
        assert!(!env.contains_key("PSEUDOLIFE_MCP_CONFIG"));
        // The container's bearer is not carried; the host's is the CLI's own.
        assert!(env.values().all(|value| value != "fixture-bearer"));
        assert!(!argv.contains(&"PSEUDOLIFE_MCP_TOKEN".to_owned()));
        assert!(text.starts_with(stdout), "{text}");
        assert!(
            text.contains("docker cp pseudolife-mcp-daemon:/data/backups/migrate-flat-abc ."),
            "{text}"
        );
        assert!(
            text.contains("`docker start pseudolife-mcp-daemon`"),
            "{text}"
        );
    }

    #[test]
    fn named_container_image_config_and_extra_networks_are_used() {
        let calls = RefCell::new(Vec::new());
        let mut env = daemon_env();
        env.push("PSEUDOLIFE_MCP_CONFIG=/state/config.yaml");
        env.push("PSEUDOLIFE_MCP_DATA_DIR=/state");
        let mut described: Value =
            serde_json::from_str(&inspect(stopped(), &env, "stack_backend")).unwrap();
        described[0]["NetworkSettings"]["Networks"]["stack_proxy"] = json!({});
        let mut host = host(
            &calls,
            vec![
                (0, described.to_string()),
                (ABSENT.0, ABSENT.1.into()),
                (
                    0,
                    "flat migration: unchanged; entries=3; capacity=10000\n".into(),
                ),
            ],
        );
        let args = arguments(&[
            "--container",
            "my-daemon",
            "--image",
            "pseudolife-daemon-rust:checkout",
            "--apply",
            "--external-recovery-verified",
        ]);
        let text = docker_migrate(&args, &mut host).unwrap();
        let calls = calls.take();
        assert_eq!(calls[0].0[3], "my-daemon");
        assert_eq!(calls[1].0[3], "my-daemon-migrate-flat");
        let argv = &calls[2].0;
        let joined = argv.join(" ");
        assert!(
            joined.contains(&format!(
                "--name my-daemon-migrate-flat --volumes-from {ID}"
            )),
            "{joined}"
        );
        assert!(
            joined.contains("--network stack_backend --network stack_proxy"),
            "{joined}"
        );
        assert!(
            joined.contains("--env PSEUDOLIFE_MCP_DATABASE_URL --env PSEUDOLIFE_MCP_CONFIG"),
            "{joined}"
        );
        assert!(
            joined
                .contains("pseudolife-daemon-rust:checkout migrate-flat --apply --data-dir /state"),
            "{joined}"
        );
        let env = calls[2].1.as_ref().unwrap();
        assert_eq!(env["PSEUDOLIFE_MCP_CONFIG"], "/state/config.yaml");
        // Nothing was backed up: no copy step, only the restart.
        assert!(!text.contains("docker cp"), "{text}");
        assert!(text.contains("`docker start my-daemon`"), "{text}");
    }

    #[test]
    fn a_running_or_restarting_container_is_refused_with_the_stop_command() {
        for state in [
            json!({"Status": "running", "Running": true, "Restarting": false}),
            // restart: unless-stopped loops a refusing daemon.
            json!({"Status": "restarting", "Running": false, "Restarting": true}),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut host = host(
                &calls,
                vec![(0, inspect(state, &daemon_env(), "pseudolife-mcp_default"))],
            );
            let error = docker_migrate(&full(), &mut host).unwrap_err();
            assert!(
                error.contains("`docker stop pseudolife-mcp-daemon`"),
                "{error}"
            );
            assert!(error.contains("nothing changed"), "{error}");
            assert_eq!(calls.take().len(), 1, "only the inspect ran");
        }
    }

    #[test]
    fn a_missing_container_and_an_unreachable_docker_are_told_apart() {
        // Both inspects fail; the server version's exit tells them apart.
        let unreachable = "Docker is not answering here (`docker info` shows why); start Docker, or run this as a user allowed to use it";
        for (version, expected) in [
            (
                (0, "29.9.3\n".to_owned()),
                "Docker has no container named pseudolife-mcp-daemon; pass --container",
            ),
            ((1, "\n".to_owned()), unreachable),
            ((1, "command timed out".to_owned()), unreachable),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut host = host(&calls, vec![(ABSENT.0, ABSENT.1.into()), version]);
            let error = docker_migrate(&full(), &mut host).unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(error.contains("nothing changed"), "{error}");
            let calls = calls.take();
            assert_eq!(calls.len(), 2, "no run");
            assert_eq!(
                calls[1].0[1..],
                ["version", "--format", "{{.Server.Version}}"]
            );
        }
    }

    #[test]
    fn an_undescribed_or_urlless_container_is_refused_before_any_run() {
        for (reply, expected) in [
            ((0, "[]".to_owned()), "described no container"),
            (
                (
                    0,
                    inspect(stopped(), &["PSEUDOLIFE_MCP_DATA_DIR=/data"], "x"),
                ),
                "sets no PSEUDOLIFE_MCP_DATABASE_URL",
            ),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut host = host(&calls, vec![reply]);
            let error = docker_migrate(&full(), &mut host).unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(error.contains("nothing changed"), "{error}");
            assert_eq!(calls.take().len(), 1, "only the inspect ran");
        }
    }

    #[test]
    fn a_config_file_mounted_on_its_own_is_refused_before_any_run() {
        let mut described: Value =
            serde_json::from_str(&inspect(stopped(), &daemon_env(), "pseudolife-mcp_default"))
                .unwrap();
        described[0]["Mounts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"Type": "bind", "Source": "/srv/pseudolife/config.yaml", "Destination": "/data/config.yaml"}));
        let calls = RefCell::new(Vec::new());
        let mut mounted = host(&calls, vec![(0, described.to_string())]);
        let error = docker_migrate(&full(), &mut mounted).unwrap_err();
        assert!(
            error.contains("mounts its config file /data/config.yaml on its own (from /srv/pseudolife/config.yaml)"),
            "{error}"
        );
        assert!(error.contains("nothing changed"), "{error}");
        assert_eq!(calls.take().len(), 1, "only the inspect ran");
        // Near miss: the directory mounted, not the file, runs.
        let calls = RefCell::new(Vec::new());
        let mut host = host(
            &calls,
            to_the_run((
                0,
                "flat migration: unchanged; entries=0; capacity=1\n".into(),
            )),
        );
        docker_migrate(&full(), &mut host).unwrap();
        assert_eq!(calls.take().len(), 3);
    }

    #[test]
    fn an_earlier_migration_container_is_refused_before_a_second_run() {
        let calls = RefCell::new(Vec::new());
        let mut host = host(
            &calls,
            vec![
                (
                    0,
                    inspect(stopped(), &daemon_env(), "pseudolife-mcp_default"),
                ),
                (0, json!([{"State": {"Status": "running"}}]).to_string()),
            ],
        );
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        assert!(
            error.contains("the migration container pseudolife-mcp-daemon-migrate-flat already exists (running)"),
            "{error}"
        );
        assert!(
            error.contains("`docker stop pseudolife-mcp-daemon-migrate-flat`"),
            "{error}"
        );
        assert!(error.contains("nothing changed"), "{error}");
        assert_eq!(calls.take().len(), 2, "no run");
    }

    #[test]
    fn failures_inside_the_image_keep_their_own_words() {
        // An inner refusal after the image was pulled (docker 29's stderr
        // order), docker's own failure, and a killed migration.
        let pulled = format!(
            "Unable to find image 'ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:9.9.9' locally\n\
             9.9.9: Pulling from pseudogiant-xr/pseudolife-daemon-rust\n\
             Status: Downloaded newer image for ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:9.9.9\n\
             {RECOVERY_WARNING}\n\
             migrate-flat refused: the bank writer is running; stop the daemon and retry migrate-flat --apply; nothing changed\n"
        );
        let conflict = "docker: Error response from daemon: Conflict. The container name \"/pseudolife-mcp-daemon-migrate-flat\" is already in use by container \"8e28\". You have to remove (or rename) that container to be able to reuse that name.\n\nRun 'docker run --help' for more information".to_owned();
        for (reply, expected, nothing_changed) in [
            (
                (1, pulled),
                "migrate-flat refused: the bank writer is running",
                true,
            ),
            (
                (125, conflict),
                "docker could not start the migration (exit 125: Error response from daemon: Conflict.",
                true,
            ),
            (
                (137, "killed".to_owned()),
                "ended without finishing (exit 137: killed); if `docker ps` lists pseudolife-mcp-daemon-migrate-flat, it is still running",
                false,
            ),
            (
                (1, "command timed out".to_owned()),
                "`docker stop pseudolife-mcp-daemon-migrate-flat`",
                false,
            ),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut host = host(&calls, to_the_run(reply));
            let error = docker_migrate(&full(), &mut host).unwrap_err();
            assert!(error.starts_with("migrate-flat refused: "), "{error}");
            assert!(error.contains(expected), "{error}");
            assert_eq!(
                error.contains("nothing changed"),
                nothing_changed,
                "{error}"
            );
            // The host already printed the recovery warning once.
            assert!(!error.contains("WARNING"), "{error}");
            assert!(!error.contains("Pulling"), "{error}");
            assert!(!error.contains("docker run --help"), "{error}");
            assert_eq!(error.matches("migrate-flat refused:").count(), 1, "{error}");
        }
    }

    #[test]
    fn a_failure_after_the_backup_names_the_copy_and_the_docker_retry() {
        let marker = json!({"backup": {
            "dump": "/data/backups/migrate-flat-abc/pseudolife_lite_memory-1.sql.gz",
            "state": "/data/backups/migrate-flat-abc/pseudolife_lite_state-1.tar.gz",
        }});
        let committed = committed_error(&marker, "config replacement failed");
        let calls = RefCell::new(Vec::new());
        let mut committed_host = host(
            &calls,
            vec![
                (0, inspect(stopped(), &daemon_env(), "my-net")),
                (ABSENT.0, ABSENT.1.into()),
                (
                    1,
                    format!("{RECOVERY_WARNING}\nmigrate-flat refused: {committed}\n"),
                ),
            ],
        );
        let args = arguments(&[
            "--container",
            "my-daemon",
            "--apply",
            "--external-recovery-verified",
        ]);
        let error = docker_migrate(&args, &mut committed_host).unwrap_err();
        assert!(
            error.starts_with(&format!("migrate-flat refused: {RETRY}")),
            "{error}"
        );
        assert!(
            error.contains("docker cp my-daemon:/data/backups/migrate-flat-abc ."),
            "{error}"
        );
        assert!(
            error.contains("`migrate-flat --apply` above means `pseudolife-mcp migrate-flat --docker --container my-daemon --apply --external-recovery-verified`"),
            "{error}"
        );
        // A killed run that printed no backup names no copy.
        let calls = RefCell::new(Vec::new());
        let mut host = host(&calls, to_the_run((137, "killed".into())));
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        assert!(!error.contains("docker cp"), "{error}");
        assert!(
            error.contains("run `pseudolife-mcp migrate-flat --docker --apply --external-recovery-verified` again"),
            "{error}"
        );
    }

    fn inner_refusal(dir: &str, kind: std::io::ErrorKind) -> String {
        format!(
            "{RECOVERY_WARNING}\nmigrate-flat refused: {}\n",
            unreplaceable(Path::new(dir), &std::io::Error::from(kind))
        )
    }

    #[test]
    fn an_unwritable_state_directory_names_the_entrypoints_repair() {
        let start = "`docker start pseudolife-mcp-daemon`, then `docker stop pseudolife-mcp-daemon` once it is up or refusing";
        let calls = RefCell::new(Vec::new());
        let inner = inner_refusal("/data", std::io::ErrorKind::PermissionDenied);
        let mut denied = host(&calls, to_the_run((1, inner)));
        let error = docker_migrate(&full(), &mut denied).unwrap_err();
        assert!(error.contains(start), "{error}");
        assert!(error.contains("nothing changed"), "{error}");
        assert!(!error.contains("docker cp"), "{error}");
        // Near miss: a full or read-only file system is not an ownership
        // problem, so it gets no ownership repair.
        let calls = RefCell::new(Vec::new());
        let inner = inner_refusal("/data", std::io::ErrorKind::ReadOnlyFilesystem);
        let mut host = host(&calls, to_the_run((1, inner)));
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        assert!(
            error.contains("a file could not be created in /data ("),
            "{error}"
        );
        assert!(!error.contains(NOT_WRITABLE), "{error}");
        assert!(!error.contains("docker start"), "{error}");
        assert!(!error.contains("chown"), "{error}");
    }

    #[test]
    fn a_data_directory_the_entrypoint_does_not_repair_names_the_chown() {
        for (extra, data_dir, covered) in [
            (None, "/srv/state", false),
            (None, "/data/bank", true),
            (Some("/srv /models"), "/srv/state", true),
            (Some("/srv /models"), "/data", false),
        ] {
            let data = format!("PSEUDOLIFE_MCP_DATA_DIR={data_dir}");
            let dirs = extra.map(|dirs| format!("PSEUDOLIFE_ENTRYPOINT_STATE_DIRS={dirs}"));
            let mut env: Vec<&str> = daemon_env();
            env.retain(|item| !item.starts_with("PSEUDOLIFE_MCP_DATA_DIR="));
            env.push(&data);
            if let Some(dirs) = &dirs {
                env.push(dirs);
            }
            let calls = RefCell::new(Vec::new());
            let mut host = host(
                &calls,
                vec![
                    (0, inspect(stopped(), &env, "pseudolife-mcp_default")),
                    (ABSENT.0, ABSENT.1.into()),
                    (
                        1,
                        inner_refusal(data_dir, std::io::ErrorKind::PermissionDenied),
                    ),
                ],
            );
            let args = arguments(&[
                "--image",
                "pseudolife-daemon-rust:checkout",
                "--apply",
                "--external-recovery-verified",
            ]);
            let error = docker_migrate(&args, &mut host).unwrap_err();
            assert_eq!(error.contains("`docker start"), covered, "{error}");
            assert_eq!(!error.contains("chown"), covered, "{error}");
            if !covered {
                assert!(
                    error.contains(&format!(
                        "not {data_dir}; give it that directory's root-owned files once with `docker run --rm --user 0:0 --volumes-from pseudolife-mcp-daemon --entrypoint find pseudolife-daemon-rust:checkout {data_dir} -xdev -uid 0 -exec chown -h 10001:10001 '{{}}' +`"
                    )),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn a_stopped_earlier_migration_container_is_removed_not_waited_for() {
        for (status, removed) in [
            ("created", true),
            ("exited", true),
            ("dead", true),
            ("running", false),
            ("paused", false),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut host = host(
                &calls,
                vec![
                    (
                        0,
                        inspect(stopped(), &daemon_env(), "pseudolife-mcp_default"),
                    ),
                    (0, json!([{"State": {"Status": status}}]).to_string()),
                ],
            );
            let error = docker_migrate(&full(), &mut host).unwrap_err();
            let helper = "pseudolife-mcp-daemon-migrate-flat";
            assert_eq!(
                error.contains(&format!("`docker rm {helper}`")),
                removed,
                "{error}"
            );
            assert_eq!(
                error.contains(&format!("`docker wait {helper}`")),
                !removed,
                "{error}"
            );
            assert!(error.contains("nothing changed"), "{error}");
            assert_eq!(calls.take().len(), 2, "no run");
        }
    }

    #[test]
    fn docker_start_failures_point_at_the_image_or_the_running_migration() {
        let missing = "Unable to find image 'ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:9.9.9' locally\ndocker: Error response from daemon: manifest unknown.\n\nRun 'docker run --help' for more information".to_owned();
        let calls = RefCell::new(Vec::new());
        let mut absent = host(&calls, to_the_run((125, missing)));
        let error = docker_migrate(&full(), &mut absent).unwrap_err();
        assert!(error.contains("manifest unknown"), "{error}");
        assert!(
            error.contains("pass --image with a daemon image"),
            "{error}"
        );
        assert!(error.contains("`docker login`"), "{error}");
        assert!(!error.contains("docker wait"), "{error}");
        // A name taken since the check: docker's own advice is to remove
        // it, which would kill a live migration.
        let conflict = "docker: Error response from daemon: Conflict. The container name \"/pseudolife-mcp-daemon-migrate-flat\" is already in use by container \"8e28\". You have to remove (or rename) that container to be able to reuse that name.\n".to_owned();
        let calls = RefCell::new(Vec::new());
        let mut host = host(&calls, to_the_run((125, conflict)));
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        assert!(
            error.contains("wait for it with `docker wait pseudolife-mcp-daemon-migrate-flat` rather than removing it"),
            "{error}"
        );
        assert!(!error.contains("--image"), "{error}");
    }

    /// A host whose migration run writes `chunks` to its stderr sink one by
    /// one and records, after each, everything printed so far; it then
    /// returns `code` with the whole stderr, as the capture does.
    fn live_host<'a>(
        shown: &'a std::sync::Mutex<String>,
        snapshots: &'a std::sync::Mutex<Vec<String>>,
        chunks: Vec<&'static str>,
        code: i32,
    ) -> DockerHost<'a> {
        let mut replies = to_the_run((code, chunks.concat())).into_iter();
        DockerHost {
            docker: Some("docker".into()),
            environment: Environment::new(),
            run: Box::new(move |_, _, _, mut sink| {
                let reply = replies.next().expect("an unexpected docker call");
                if replies.len() == 0 {
                    for chunk in &chunks {
                        if let Some(sink) = sink.as_deref_mut() {
                            sink(chunk.as_bytes());
                        }
                        snapshots
                            .lock()
                            .unwrap()
                            .push(shown.lock().unwrap().clone());
                    }
                }
                reply
            }),
            echo: Box::new(move |text| shown.lock().unwrap().push_str(text)),
        }
    }

    #[test]
    fn the_migrations_stderr_is_shown_while_it_runs() {
        // #2116: an image pull (and anything else docker says before the
        // migration ends) was held until the run returned.
        let shown = std::sync::Mutex::new(String::new());
        let snapshots = std::sync::Mutex::new(Vec::new());
        let refusal = "migrate-flat refused: the bank writer is running; stop the daemon and retry migrate-flat --apply; nothing changed\n";
        let mut host = live_host(
            &shown,
            &snapshots,
            vec![
                "Unable to find image 'ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:9.9.9' locally\n9.9.9: Pull",
                "ing from pseudogiant-xr/pseudolife-daemon-rust\r\n",
                "WARNING: external recovery acknowledged for this bank AND config; use your rehearsed tooling to restore the backup pair; no automatic restore is available.\n",
                BACKING_UP,
                "\n",
                refusal,
            ],
            1,
        );
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        drop(host);
        let snapshots = snapshots.into_inner().unwrap();
        let shown = shown.into_inner().unwrap();
        // Shown before the run returned, a whole line at a time, even when a
        // line arrives in two chunks.
        assert!(
            snapshots[0].ends_with(
                "Unable to find image 'ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:9.9.9' locally\n"
            ),
            "{snapshots:?}"
        );
        assert!(
            snapshots[1].ends_with("9.9.9: Pulling from pseudogiant-xr/pseudolife-daemon-rust\n"),
            "{snapshots:?}"
        );
        // The migration's own line before its dump, shown as it starts.
        assert!(
            snapshots[4].ends_with(&format!("{BACKING_UP}\n")),
            "{snapshots:?}"
        );
        // The host's own warning, once; the migration's copy is dropped.
        assert_eq!(
            shown.matches("WARNING: external recovery").count(),
            1,
            "{shown}"
        );
        assert!(
            shown.starts_with(&format!("{RECOVERY_WARNING}\n")),
            "{shown}"
        );
        // The refusal is printed once, by the final message.
        assert!(!shown.contains("migrate-flat refused:"), "{shown}");
        assert!(error.starts_with(refusal.trim_end()), "{error}");

        // docker's own advice for a name in use (remove the container) is
        // replaced, not shown.
        let shown = std::sync::Mutex::new(String::new());
        let snapshots = std::sync::Mutex::new(Vec::new());
        let mut host = live_host(
            &shown,
            &snapshots,
            vec![
                "docker: Error response from daemon: Conflict. The container name \"/pseudolife-mcp-daemon-migrate-flat\" is already in use by container \"8e28\". You have to remove (or rename) that container to be able to reuse that name.\n",
                "\nRun 'docker run --help' for more information",
            ],
            125,
        );
        let error = docker_migrate(&full(), &mut host).unwrap_err();
        drop(host);
        let shown = shown.into_inner().unwrap();
        assert!(!shown.contains("remove (or rename)"), "{shown}");
        assert!(!shown.contains("docker run --help"), "{shown}");
        assert!(error.contains("rather than removing it"), "{error}");
    }

    #[test]
    fn a_successful_runs_report_is_left_to_the_final_message() {
        // The report is stdout, which only the final message prints; the
        // live echo carries the host's own lines and stderr, never stdout.
        let echoed = std::sync::Mutex::new(String::new());
        let report = "flat migration: migrated; entries=3; capacity=10000\nbank dump: /data/backups/migrate-flat-abc/pseudolife_lite_memory-1.sql.gz\n";
        let calls = RefCell::new(Vec::new());
        let mut host = host(&calls, to_the_run((0, report.into())));
        host.echo = Box::new(|text| echoed.lock().unwrap().push_str(text));
        let text = docker_migrate(&full(), &mut host).unwrap();
        drop(host);
        assert!(text.starts_with(report), "{text}");
        let echoed = echoed.into_inner().unwrap();
        assert!(!echoed.contains("flat migration:"), "{echoed}");
        assert!(
            echoed.contains("show here as they come, and its report when it ends"),
            "{echoed}"
        );
    }

    #[test]
    #[ignore = "spawns a real child; run by hand on each OS (#2116)"]
    fn the_runner_hands_over_stderr_before_the_child_exits() {
        // The real runner's tee: a line the child writes, then a pause,
        // reaches the sink well before the child ends.
        #[cfg(unix)]
        let argv: Vec<String> = [
            "sh",
            "-c",
            "echo first >&2; sleep 3; echo second >&2; echo out",
        ]
        .map(str::to_owned)
        .to_vec();
        #[cfg(windows)]
        let argv: Vec<String> = [
            "cmd",
            "/d",
            "/c",
            "echo first 1>&2 & ping -n 4 127.0.0.1 >nul & echo second 1>&2 & echo out",
        ]
        .map(str::to_owned)
        .to_vec();
        let started = std::time::Instant::now();
        let mut seen: Vec<(std::time::Duration, String)> = Vec::new();
        let (code, out) = super::super::update::seams::run_cli_tee_stderr(
            &argv,
            None,
            60,
            &mut |bytes: &[u8]| {
                seen.push((
                    started.elapsed(),
                    String::from_utf8_lossy(bytes).into_owned(),
                ))
            },
        );
        let ended = started.elapsed();
        assert_eq!(code, 0, "{out}");
        assert_eq!(out.trim(), "out");
        let first = seen
            .iter()
            .find(|(_, text)| text.contains("first"))
            .expect("first line seen");
        assert!(
            ended - first.0 >= std::time::Duration::from_secs(2),
            "first line at {:?}, child ended at {ended:?}: {seen:?}",
            first.0
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("second")),
            "{seen:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "spawns a real child; run by hand on Unix (#2116)"]
    fn a_stalled_sink_does_not_hold_up_the_timeout() {
        // A user's stderr that stops draining (a paused terminal, a pipe
        // nobody reads) must not keep the runner from timing the child out
        // or forwarding an interrupt: the child here is killed at its 2 s
        // timeout although the sink stalls for 6 s on the first line.
        let marks = std::env::temp_dir().join(format!("w170-stall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&marks);
        fs::create_dir_all(&marks).unwrap();
        let script = format!(
            "echo first >&2; i=1; while [ $i -le 10 ]; do sleep 1; : > '{}/m'$i; i=$((i+1)); done",
            marks.display()
        );
        let argv: Vec<String> = vec!["sh".into(), "-c".into(), script];
        let (code, out) =
            super::super::update::seams::run_cli_tee_stderr(&argv, None, 2, &mut |_: &[u8]| {
                std::thread::sleep(std::time::Duration::from_secs(6))
            });
        assert_eq!((code, out.as_str()), (1, "command timed out"));
        std::thread::sleep(std::time::Duration::from_secs(2));
        let left: Vec<String> = fs::read_dir(&marks)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let _ = fs::remove_dir_all(&marks);
        assert!(
            !left.iter().any(|name| name == "m4"),
            "the child outlived its timeout: {left:?}"
        );
    }

    #[test]
    fn backup_directory_reads_both_report_forms() {
        assert_eq!(
            backup_directory("bank dump: /data/backups/migrate-flat-a/x.sql.gz\n").as_deref(),
            Some("/data/backups/migrate-flat-a")
        );
        assert_eq!(
            backup_directory(
                "…; bank dump /data/backups/migrate-flat-b/x.sql.gz; state archive /y"
            )
            .as_deref(),
            Some("/data/backups/migrate-flat-b")
        );
        assert_eq!(
            backup_directory("bank dump '/data/back ups/migrate-flat-c/x.sql.gz'; state")
                .as_deref(),
            Some("/data/back ups/migrate-flat-c"),
            "a quoted path with a space stays whole"
        );
        assert_eq!(
            backup_directory("bank dump <dump>; state archive <archive>"),
            None
        );
        assert_eq!(backup_directory("no backup here"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_bank_warns_of_the_next_eviction() {
        for (entries, limit, full) in [
            (9999, 10000, false),
            (10000, 10000, true),
            (10001, 10001, true),
        ] {
            let output =
                report(&json!({"status": "migrated", "entries": entries, "capacity": limit}));
            assert!(output.starts_with(&format!(
                "flat migration: migrated; entries={entries}; capacity={limit}\n"
            )));
            for phrase in [
                "bank is full",
                "each new note deletes an old one",
                "memory.miras.preset to custom",
                "memory.miras.bands",
                "balanced band named flat",
                "max_entries above",
                "config.yaml",
                "before starting",
            ] {
                assert_eq!(
                    output.lines().skip(1).any(|line| line.contains(phrase)),
                    full,
                    "{output}"
                );
            }
        }
    }

    #[test]
    fn a_config_edited_during_planning_is_not_replaced() {
        let dir = std::env::temp_dir().join(format!("migrate-edit-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("config.yaml");
        let edited = b"max_entries: 16000\n";
        fs::write(&path, edited).unwrap();
        let result = replace_config(&path, b"max_entries: 7000\n", b"max_entries: 10000\n");
        assert_eq!(fs::read(&path).unwrap(), edited);
        assert!(result.unwrap_err().contains("changed"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_retry_cannot_hand_the_config_to_another_owner() {
        let path = std::env::temp_dir().join(format!("migrate-owner-{}", uuid::Uuid::new_v4()));
        fs::write(&path, b"memory: {}\n").unwrap();
        let me = rustix::process::geteuid().as_raw();
        require_config_owner(&path, me).unwrap();
        let error = require_config_owner(&path, me ^ 1).unwrap_err();
        assert!(error.contains("daemon account owns config.yaml"));
        assert!(error.contains("retry as that account"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn older_plans_are_checked_by_limit_before_backup() {
        for (entries, limit, safe) in [
            (7000, 7000, false),
            (1, 5250, false),
            (10001, 10000, false),
            (7000, 16000, true),
        ] {
            let planned = json!({"capacity": limit});
            assert_eq!(require_capacity(&planned, entries).is_ok(), safe);
        }
    }

    #[test]
    fn postcommit_read_failure_reports_committed_bank() {
        let reason = read_config(&std::env::temp_dir()).unwrap_err();
        assert!(reason.contains("nothing changed"));
        let marker = json!({"backup": {"dump": "bank.sql.gz", "state": "state.tgz"}});
        let message = committed_error(&marker, &reason);
        assert!(message.starts_with(RETRY));
        assert!(message.contains("config.yaml must be an existing regular file"));
        assert!(!message.contains("nothing changed"));
    }

    #[test]
    fn an_unreplaceable_config_is_refused_before_anything_changes() {
        let dir = std::env::temp_dir().join(format!(
            "migrate-flat-replaceable-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join("config.yaml");
        fs::write(&config, b"memory: {}\n").unwrap();
        require_replaceable(&config).unwrap();
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "the probe is removed"
        );
        // Near miss: a directory that is missing is not an account's
        // permission problem, and the refusal names what the OS said.
        let error = require_replaceable(&dir.join("absent").join("config.yaml")).unwrap_err();
        assert!(!error.contains(NOT_WRITABLE), "{error}");
        assert!(error.contains("a file could not be created in"), "{error}");
        assert!(error.contains("nothing changed"), "{error}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
            let result = require_replaceable(&config);
            // root writes anyway; every other account is refused.
            let bypasses = fs::write(dir.join("root-check"), b"").is_ok();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            let _ = fs::remove_file(dir.join("root-check"));
            if !bypasses {
                assert!(result.unwrap_err().contains(NOT_WRITABLE));
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_backup_waits_for_a_replaceable_config() {
        let dir = std::env::temp_dir().join(format!(
            "migrate-flat-order-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join("config.yaml");
        fs::write(&config, b"memory: {}\n").unwrap();
        let backed_up = std::cell::Cell::new(false);
        let announced = std::cell::Cell::new(false);
        let backup = || {
            // #2116: the line that says a long dump is starting comes first.
            assert!(announced.get(), "the backup started unannounced");
            backed_up.set(true);
            Ok("pair")
        };
        assert_eq!(
            back_up_if_replaceable(&config, || announced.set(true), backup),
            Ok("pair")
        );
        assert!(backed_up.get());
        // A config that cannot be replaced afterwards stops the run before
        // the backup, the first step that changes anything, and before its
        // announcement.
        backed_up.set(false);
        announced.set(false);
        let unreplaceable = dir.join("absent").join("config.yaml");
        let error = back_up_if_replaceable(
            &unreplaceable,
            || announced.set(true),
            || {
                backed_up.set(true);
                Ok("pair")
            },
        )
        .unwrap_err();
        assert!(!backed_up.get(), "the backup ran: {error}");
        assert!(!announced.get(), "a refused run announced a backup");
        assert!(error.contains("nothing changed"), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_write_failure_names_its_real_cause() {
        use std::io::{Error, ErrorKind};
        let dir = Path::new("state");
        let denied = unreplaceable(dir, &Error::from(ErrorKind::PermissionDenied));
        assert!(
            denied.starts_with(&format!("state {NOT_WRITABLE}, ")),
            "{denied}"
        );
        assert!(
            denied.ends_with("nothing changed; make that directory writable by the account running migrate-flat, then retry"),
            "{denied}"
        );
        for error in [
            Error::from(ErrorKind::StorageFull),
            Error::from(ErrorKind::ReadOnlyFilesystem),
            Error::from(ErrorKind::NotFound),
        ] {
            let text = unreplaceable(dir, &error);
            assert!(!text.contains(NOT_WRITABLE), "{text}");
            assert!(
                text.starts_with(&format!("a file could not be created in state ({error})")),
                "{text}"
            );
            assert!(
                text.ends_with("nothing changed; fix that, then retry"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_failed_replacement_after_the_commit_names_its_cause() {
        let dir = std::env::temp_dir().join(format!(
            "migrate-flat-replace-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let error = replace_config(&dir.join("config.yaml"), b"y", b"x").unwrap_err();
        assert!(error.starts_with("config replacement failed ("), "{error}");
        assert!(!error.contains("nothing changed"), "{error}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
            let result = replace_config(&dir.join("config.yaml"), b"y", b"x");
            let bypasses = fs::write(dir.join("root-check"), b"").is_ok();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(&dir).unwrap();
            if !bypasses {
                let error = result.unwrap_err();
                assert!(
                    error.starts_with(&format!(
                        "config replacement failed: {} {NOT_WRITABLE}; make that directory writable",
                        dir.display()
                    )),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn planner_does_not_inherit_database_url() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::migrate_flat::tests::planner_environment_child",
                "--ignored",
                "--nocapture",
            ])
            .env(
                "PSEUDOLIFE_MCP_DATABASE_URL",
                "fixture-must-not-reach-planner",
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    fn exiting_planner(reason: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "cli::migrate_flat::tests::planner_exit_child",
                "--ignored",
                "--nocapture",
            ])
            .env("PSEUDOLIFE_TEST_PLANNER_STDERR", reason);
        command
    }

    #[test]
    fn planner_stderr_precedes_broken_input_pipe() {
        // Coverage of stderr precedence, not RED evidence for the diagnostic
        // changes: this also passes on the earlier planner implementation.
        let message = run_planner(
            exiting_planner("migrate-flat refused: fixture planner rejected the config"),
            Path::new("fixture-daemon"),
            &vec![b'x'; 1024 * 1024],
        )
        .unwrap_err();
        assert_eq!(message, "fixture planner rejected the config");
    }

    #[test]
    fn entry_lock_failure_classifies_only_contention() {
        use tokio_postgres::error::SqlState;
        assert!(
            entry_lock_error(Some(&SqlState::LOCK_NOT_AVAILABLE))
                .contains("entry lock unavailable; stop all bank writers")
        );
        for code in [
            None,
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            Some(&SqlState::CONNECTION_FAILURE),
        ] {
            let message = entry_lock_error(code);
            assert!(
                message.contains(
                    "entry table lock failed; check database connectivity and permissions"
                )
            );
            assert!(!message.contains("stop all bank writers"));
        }
    }

    #[test]
    fn old_planner_names_matching_binary_fix() {
        for reason in [
            "",
            "storage resolution refused: the Rust daemon requires PSEUDOLIFE_MCP_DATABASE_URL",
        ] {
            let message = run_planner(
                exiting_planner(reason),
                Path::new("fixture-daemon"),
                &vec![b'x'; 1024 * 1024],
            )
            .unwrap_err();
            assert_eq!(
                message,
                "the planner at fixture-daemon does not support migrate-flat-config; install the matching daemon binary on the bank host; nothing changed"
            );
        }
    }

    #[test]
    #[ignore = "early-exit subprocess probe"]
    fn planner_exit_child() {
        eprint!(
            "{}",
            std::env::var("PSEUDOLIFE_TEST_PLANNER_STDERR").unwrap()
        );
        std::process::exit(1);
    }

    #[test]
    #[ignore = "subprocess probe launched with an explicit database URL"]
    fn planner_environment_child() {
        assert_eq!(
            std::env::var("PSEUDOLIFE_MCP_DATABASE_URL").unwrap(),
            "fixture-must-not-reach-planner"
        );
        #[cfg(windows)]
        let mut command = {
            let mut command = planner_command(Path::new("cmd.exe"));
            command.args([
                "/D",
                "/C",
                "if defined PSEUDOLIFE_MCP_DATABASE_URL (exit 1) else (exit 0)",
            ]);
            command
        };
        #[cfg(unix)]
        let mut command = {
            let mut command = planner_command(Path::new("/bin/sh"));
            command.args(["-c", "test -z \"${PSEUDOLIFE_MCP_DATABASE_URL+x}\""]);
            command
        };
        assert!(command.status().unwrap().success());
    }
}
