//! Read-only companion lifecycle; recovery never requires a healthy writer.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
};
const SERVICE: &str = "pseudolife-rust-shadow";
const PASSWORD: &str = "PSEUDOLIFE_SHADOW_DB_PASSWORD";
const CONFIG_LABEL: &str = "org.pseudolife.shadow.configuration";
const REMOVE: &str = "update --engine python --shadow --checkout <repo>";
const RETRY: &str = "update --engine rust --shadow --checkout <repo>";

fn compose_call(
    u: &Update,
    base: &[String],
    env: &Environment,
    tail: &[&str],
    timeout: u64,
) -> (i32, String) {
    let mut args = vec!["compose".into()];
    args.extend_from_slice(base);
    args.extend(tail.iter().map(|s| s.to_string()));
    u.command(&args, Some(env), timeout, false)
}
fn companion(u: &Update, base: &[String], env: &Environment) -> Result<Option<String>> {
    let (code, out) = compose_call(u, base, env, &["ps", "-a", "-q", SERVICE], 60);
    let ids: Vec<_> = out.split_whitespace().collect();
    if code != 0 || ids.len() > 1 {
        return Err(UpdateError::usage(
            "cannot identify the project's shadow; restore its Compose configuration and retry; nothing was changed",
        ));
    }
    Ok(ids.first().map(|s| s.to_string()))
}
pub(super) fn remove(
    u: &mut Update,
    ops: &Path,
    base: &[String],
    environment: &Environment,
) -> Result<()> {
    let overlay = ops.join("docker-compose.rust-shadow.yml");
    if !overlay.is_file() {
        return Err(UpdateError::usage(
            "shadow overlay is missing; restore ops/docker-compose.rust-shadow.yml and retry; nothing was changed",
        ));
    }
    let mut base = base.to_vec();
    base.extend(["-f".into(), overlay.to_string_lossy().into_owned()]);
    let mut env = environment.clone();
    env.insert(PASSWORD.into(), "unused-for-removal".into());
    if companion(u, &base, &env)?.is_none() {
        u.step("no Rust shadow is installed; Python is unchanged");
        return Ok(());
    }
    if compose_call(u, &base, &env, &["rm", "--stop", "--force", SERVICE], 120).0 != 0 {
        return Err(UpdateError::new(format!(
            "could not remove the Rust shadow; retry {REMOVE}; Python is unchanged"
        )));
    }
    u.step("removed the Rust shadow; Python is unchanged (model cache and password retained for reuse)");
    Ok(())
}

pub(super) trait AppendFile: Read + Write + Seek {
    fn truncate(&mut self, len: u64) -> std::io::Result<()>;
    fn sync(&mut self) -> std::io::Result<()>;
}
impl AppendFile for File {
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        self.set_len(len)
    }
    fn sync(&mut self) -> std::io::Result<()> {
        self.sync_all()
    }
}
pub(super) fn append_checked(
    file: &mut impl AppendFile,
    original: &[u8],
    addition: &[u8],
) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut current = vec![];
    file.read_to_end(&mut current)?;
    if current != original {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "host env changed during shadow build",
        ));
    }
    let result = (|| {
        file.write_all(addition)?;
        file.sync()
    })();
    if result.is_err() {
        // File is unbuffered: truncate the descriptor directly. Never flush or
        // retry pending output after ENOSPC, including a short first write.
        file.truncate(original.len() as u64)?;
        file.sync()?;
    }
    result
}
fn save_password(path: &Path, original: Option<&[u8]>, password: &str) -> Result<()> {
    let addition = format!("\n{PASSWORD}={password}\n");
    if let Some(original) = original {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        append_checked(&mut file,original,addition.as_bytes()).map_err(|e|if e.kind()==std::io::ErrorKind::InvalidData{UpdateError::new("the host env file changed during the shadow build; its edits were preserved; retry after the configuration is settled")}else{UpdateError::new("cannot save the shadow setup files")})
    } else {
        // atomic_create refuses an intervening file instead of overwriting it.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        crate::board::state::atomic_create(path, addition.as_bytes()).map_err(|_| {
            UpdateError::new(
                "cannot save the shadow setup files; an intervening host env file was preserved",
            )
        })
    }
}
fn dsn_matches(value: &Value, db: &str, user: Option<&str>, password: Option<&str>) -> bool {
    let Some(value) = value.as_str() else {
        return false;
    };
    // Reuse the native libpq grammar rather than accepting a URL by substring.
    let Ok(dsn) = crate::pg::Dsn::parse(value) else {
        return false;
    };
    // tokio-postgres's parser handles both libpq keyword strings and URLs.
    let Ok(config) = value.parse::<tokio_postgres::Config>() else {
        return false;
    };
    let _ = dsn;
    let host = config.get_hosts();
    let ports = config.get_ports();
    matches!(host, [tokio_postgres::config::Host::Tcp(h)] if h=="pseudolife-pg")
        && (ports.is_empty() || ports == [5432])
        && config.get_dbname() == Some(db)
        && user.is_none_or(|u| config.get_user() == Some(u))
        && password.is_none_or(|p| config.get_password() == Some(p.as_bytes()))
}
fn config(u: &Update, base: &[String], env: &Environment) -> Result<Value> {
    let (code, out) = compose_call(u, base, env, &["config", "--format", "json"], 60);
    serde_json::from_str(&out).ok().filter(|_:&Value|code==0).ok_or_else(||UpdateError::usage("cannot resolve the Compose project; check its files and env file, then retry; nothing was changed"))
}
fn gate(
    u: &mut Update,
    url: &str,
    token: &str,
    version: &str,
    schema: i64,
    retries: usize,
) -> Result<Value> {
    let old_url = std::mem::replace(&mut u.o.daemon_url, url.into());
    let old_retries = std::mem::replace(&mut u.o.health_retries, retries);
    let result = u.wait_health(Some(version), Some(schema), token, true);
    u.o.daemon_url = old_url;
    u.o.health_retries = old_retries;
    result
}
fn stable(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            let mut result = serde_json::Map::new();
            for key in keys {
                result.insert(key.clone(), stable(&map[key]));
            }
            Value::Object(result)
        }
        Value::Array(a) => Value::Array(a.iter().map(stable).collect()),
        _ => value.clone(),
    }
}
struct Cleanup {
    args: Vec<String>,
    env: Environment,
    armed: bool,
    // Fields drop after the cleanup body, so cancellation cannot bypass removal.
    #[cfg(unix)]
    _signals: signals::Guard,
}
impl Cleanup {
    fn new(args: Vec<String>, env: Environment) -> Result<Self> {
        Ok(Self {
            args,
            env,
            armed: true,
            #[cfg(unix)]
            _signals: signals::Guard::new()?,
        })
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.armed {
            #[cfg(unix)]
            let _cleanup_signal = signals::CleanupSignal::new();
            let _ = run_cli(&self.args, Some(&self.env), 120, false);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    u: &mut Update,
    repo: &Path,
    ops: &Path,
    base: &[String],
    environment: &Environment,
    tree: &seams::Tree,
    writer_config: &Value,
    running: &Value,
    pg: &str,
    user: &str,
    db: &str,
    token: &str,
    version: &str,
    schema: i64,
) -> Result<()> {
    for path in [
        "ops/docker-compose.rust-shadow.yml",
        "ops/Dockerfile.daemon-rust",
        "ops/sql/shadow_reader_role.sql",
        "rust/daemon/src/config.rs",
    ] {
        if !repo.join(path).is_file() {
            return Err(UpdateError::usage(
                "shadow support is missing (overlay, Rust image, SELECT-only role or PSEUDOLIFE_READ_ONLY); update the checkout to current master and retry; nothing was changed",
            ));
        }
    }
    if !fs::read_to_string(repo.join("rust/daemon/src/config.rs"))?.contains("PSEUDOLIFE_READ_ONLY")
    {
        return Err(UpdateError::usage(
            "shadow support is missing PSEUDOLIFE_READ_ONLY; update the checkout and retry; nothing was changed",
        ));
    }
    if running["Config"]["Labels"][engine::ENGINE_LABEL] == "rust" {
        // The shadow compares the Rust daemon with a Python writer; the
        // Python daemon is retired and a current checkout no longer builds it.
        return Err(UpdateError::usage(
            "shadow mode runs a read-only Rust shadow beside a Python daemon, and this host already runs the Rust daemon, so there is nothing to shadow; nothing was changed",
        ));
    }
    let path = ops.join(".env");
    let original = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let text = original
        .as_deref()
        .map(std::str::from_utf8)
        .transpose()
        .map_err(|_| UpdateError::usage("the host env file must be UTF-8; nothing was changed"))?
        .unwrap_or("");
    let assignments: Vec<_> = text
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("export ")
                .unwrap_or(line.trim())
                .split_once('=')
        })
        .filter(|(k, _)| k.trim() == PASSWORD)
        .map(|(_, v)| v.trim())
        .collect();
    if assignments.len() > 1
        || assignments.first().is_some_and(|v| {
            v.is_empty()
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
    {
        return Err(UpdateError::usage(
            "PSEUDOLIFE_SHADOW_DB_PASSWORD must be one URL-safe value in the host env file; fix it and retry; nothing was changed",
        ));
    }
    let save = assignments.is_empty();
    let password = assignments
        .first()
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
        });
    let mut env = environment.clone();
    env.insert(PASSWORD.into(), password.clone());
    env.insert(
        "PSEUDOLIFE_SHADOW_DB_NAME".into(),
        percent_encoding::utf8_percent_encode(db, percent_encoding::NON_ALPHANUMERIC).to_string(),
    );
    let mut compose = base.to_vec();
    compose.extend([
        "-f".into(),
        ops.join("docker-compose.rust-shadow.yml")
            .to_string_lossy()
            .into_owned(),
    ]);
    let resolved = config(u, &compose, &env)?;
    let main = &writer_config["services"][DAEMON_SERVICE];
    let service = &resolved["services"][SERVICE];
    let settings = &service["environment"];
    if !dsn_matches(
        &main["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"],
        db,
        None,
        None,
    ) || !dsn_matches(
        &settings["PSEUDOLIFE_MCP_DATABASE_URL"],
        db,
        Some("pseudolife_shadow"),
        Some(&password),
    ) {
        return Err(UpdateError::usage(
            "shadow must use pseudolife_shadow on the writer's project PostgreSQL bank; restore its Compose bank settings and retry; nothing was changed",
        ));
    }
    if settings["PSEUDOLIFE_READ_ONLY"] != "1"
        || ["PSEUDOLIFE_MCP_TOKEN", "PSEUDOLIFE_MCP_TOKENS"]
            .iter()
            .any(|k| {
                settings.get(*k).unwrap_or(&Value::Null)
                    != main["environment"].get(*k).unwrap_or(&Value::Null)
            })
    {
        return Err(UpdateError::usage(
            "shadow needs read-only mode and the writer's bearer configuration; restore the shadow overlay and retry; nothing was changed",
        ));
    }
    let data: Vec<_> = service["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["target"] == "/data")
        .collect();
    let actual = running["Mounts"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["Destination"] == "/data"))
        .and_then(|v| v["Name"].as_str());
    if data.len() != 1
        || data[0]["read_only"] != true
        || data[0]["type"] != "volume"
        || data[0]["source"]
            .as_str()
            .and_then(|s| resolved["volumes"][s]["name"].as_str())
            != actual
        || resolved["services"][DAEMON_SERVICE] != *main
    {
        return Err(UpdateError::usage(
            "shadow must mount the writer's /data read-only and leave Python unchanged; restore the shadow overlay and retry; nothing was changed",
        ));
    }
    let ports = service["ports"].as_array().ok_or_else(|| {
        UpdateError::usage(
            "shadow needs its own loopback port; restore the shadow overlay; nothing was changed",
        )
    })?;
    let port = ports
        .first()
        .map(|p| {
            p["published"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| p["published"].to_string())
        })
        .unwrap_or_default();
    if ports.len() != 1
        || ports[0]["host_ip"] != "127.0.0.1"
        || ports[0]["target"] != 8765
        || port.parse::<u16>().is_err()
        || main["ports"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["published"] == ports[0]["published"])
    {
        return Err(UpdateError::usage(
            "shadow needs its own loopback port; restore PSEUDOLIFE_SHADOW_PORT=8766 and the shadow overlay, then retry; nothing was changed",
        ));
    }
    let url = format!("http://127.0.0.1:{port}");
    let mut service = service.clone();
    if let Some(labels) = service["labels"].as_object_mut() {
        labels.remove(CONFIG_LABEL);
    }
    if let Some(args) = service["build"]["args"].as_object_mut() {
        args.remove("BUILD_TIME");
    }
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&stable(
                &json!({"service":service,"volumes":resolved["volumes"],"revision":tree.sha})
            ))
            .expect("fingerprint")
        )
    );
    env.insert(
        "PSEUDOLIFE_SHADOW_CONFIGURATION".into(),
        fingerprint.clone(),
    );
    if let Some(id) = companion(u, &compose, &env)?
        && tree.dirty == "false"
    {
        let current = engine::inspect(u, &id)?;
        if current["State"]["Running"] == true
            && current["Config"]["Labels"][CONFIG_LABEL] == fingerprint
            && gate(u, &url, token, version, schema, 1).is_ok()
        {
            u.step(format!(
                "read-only Rust shadow is already healthy at {url}; nothing changed"
            ));
            return Ok(());
        }
    }
    u.step("building the read-only Rust shadow (Python remains running)...");
    if compose_call(u, &compose, &env, &["build", SERVICE], 7200).0 != 0 {
        return Err(UpdateError::new(format!(
            "shadow build failed; Python is unchanged; retry {RETRY}"
        )));
    }
    if tree_state(repo) != *tree {
        return Err(UpdateError::new(format!(
            "the checkout moved during the shadow build; Python is unchanged; retry {RETRY}"
        )));
    }
    if fs::read(&path).ok() != original {
        return Err(UpdateError::new(
            "the host env file changed during the shadow build; its edits were preserved; retry after the configuration is settled",
        ));
    }
    let setup = (|| -> Result<()> {
        if save {
            save_password(&path, original.as_deref(), &password)?;
        }
        apply_role(u, ops, pg, user, db, &env)?;
        Ok(())
    })();
    setup.map_err(|e| {
        UpdateError::new(format!(
            "{}; Python is unchanged; retry {RETRY} (the saved password is retained)",
            e.message
        ))
    })?;
    // Own exactly this Compose service from the first startup attempt. Drop
    // also cleans it during unwinding; the writer is never targeted.
    let mut args = vec![u.docker.clone(), "compose".into()];
    args.extend(compose.clone());
    args.extend([
        "rm".into(),
        "--stop".into(),
        "--force".into(),
        SERVICE.into(),
    ]);
    let cleanup = Cleanup::new(args, env.clone())?;
    if compose_call(
        u,
        &compose,
        &env,
        &[
            "up",
            "-d",
            "--no-deps",
            "--no-build",
            "--wait",
            "--wait-timeout",
            "1920",
            SERVICE,
        ],
        1980,
    )
    .0 != 0
    {
        return Err(UpdateError::new(format!(
            "shadow startup did not become ready within its provisioning budget; Python is unchanged; remove it with {REMOVE}, then retry {RETRY} (the saved password is retained)"
        )));
    }
    let retries = u.o.health_retries;
    let health = gate(u, &url, token, version, schema, retries);
    finish_start(u, &compose, &env, &url, cleanup, health)
}

/// Create or refresh the SELECT-only shadow role in the writer's PostgreSQL
/// container.
pub(super) fn apply_role(
    u: &Update,
    ops: &Path,
    pg: &str,
    user: &str,
    db: &str,
    env: &Environment,
) -> Result<()> {
    // The password never touches argv or a file: `docker exec -e` passes
    // the name only and psql reads the value with \getenv. The copied
    // script is the public role SQL, staged in a directory the
    // container's own user creates, so a non-root PostgreSQL container
    // (uid 999) can read docker cp's root-owned file and remove it.
    // Resolved: the private-state writer refuses a redirected ancestor
    // (macOS's /var -> /private/var).
    let temporary = seams::temp_root().join(format!(
        "pseudolife-shadow-{}.sql",
        uuid::Uuid::new_v4().simple()
    ));
    let mut script = format!("\\getenv shadow_password {PASSWORD}\n").into_bytes();
    script.extend(fs::read(ops.join("sql/shadow_reader_role.sql"))?);
    seams::write_atomic(&temporary, &script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644))?;
    }
    let (made, staged) = u.docker_call(&[
        "exec",
        pg,
        "mktemp",
        "-d",
        "/tmp/pseudolife-shadow-XXXXXXXX",
    ]);
    let staged = staged.trim().to_string();
    if made != 0 || !staged.starts_with("/tmp/pseudolife-shadow-") {
        let _ = fs::remove_file(&temporary);
        return Err(UpdateError::new(
            "could not stage the shadow role script in the PostgreSQL container; check that it is running and has free space in /tmp, then retry",
        ));
    }
    let remote = format!("{staged}/role.sql");
    let copied = u
        .docker_call(&[
            "cp",
            &temporary.to_string_lossy(),
            &format!("{pg}:{remote}"),
        ])
        .0;
    let applied = if copied == 0 {
        u.command(
            &[
                "exec",
                "-e",
                PASSWORD,
                pg,
                "psql",
                "-X",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                user,
                "-d",
                db,
                "-f",
                &remote,
            ]
            .map(String::from),
            Some(env),
            60,
            false,
        )
        .0
    } else {
        1
    };
    let cleaned = u.docker_call(&["exec", pg, "rm", "-rf", "--", &staged]).0;
    let local_cleaned = fs::remove_file(&temporary).is_ok();
    if cleaned != 0 || !local_cleaned {
        return Err(UpdateError::new(format!(
            "could not remove the shadow role script; remove {staged} from the PostgreSQL container and the host's temporary script before retrying"
        )));
    }
    if applied != 0 {
        return Err(UpdateError::new(
            "could not apply the SELECT-only shadow role; check PostgreSQL access and the role script's prerequisites, then retry",
        ));
    }
    Ok(())
}

fn finish_start(
    u: &mut Update,
    compose: &[String],
    env: &Environment,
    url: &str,
    mut cleanup: Cleanup,
    health: Result<Value>,
) -> Result<()> {
    match health {
        Ok(_) => {
            #[cfg(unix)]
            if signals::checkpoint() != 0 {
                return Err(UpdateError::new(
                    "shadow startup interrupted; removing the owned companion",
                ));
            }
            cleanup.armed = false;
            u.step(format!("read-only Rust shadow answers at {url}; Python is unchanged; remove it with {REMOVE}"));
            Ok(())
        }
        Err(e) => {
            #[cfg(unix)]
            if signals::checkpoint() != 0 {
                // Keep the destructor armed: ordinary commands refuse new work
                // after cancellation, while its explicit recovery scope may run.
                return Err(e);
            }
            let failed =
                compose_call(u, compose, env, &["rm", "--stop", "--force", SERVICE], 120).0 != 0;
            #[cfg(unix)]
            if signals::checkpoint() != 0 {
                // Cancellation can arrive during the removal itself. Its guard
                // defers exit to this scope, so leave recovery armed for Drop.
                return Err(e);
            }
            cleanup.armed = false;
            Err(UpdateError::new(format!(
                "{}; Python is unchanged; {}retry {RETRY} (the saved password is retained)",
                e.message,
                if failed {
                    format!("remove it with {REMOVE}, then ")
                } else {
                    String::new()
                }
            )))
        }
    }
}
#[cfg(all(test, unix))]
mod cancellation_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    struct FixtureDir(PathBuf);
    impl FixtureDir {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "pseudolife-shadow-cleanup-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn cancellation_removes_armed_shadow_before_exit() {
        for mode in ["command", "health", "delay"] {
            cancellation_case(mode);
        }
    }

    #[test]
    fn cancellation_interrupts_streaming_health() {
        cancellation_case("stream-health");
    }

    #[test]
    fn cancellation_interrupts_streaming_authenticated_read() {
        cancellation_case("stream-read");
    }

    #[test]
    fn cancellation_retries_interrupted_failure_removal() {
        cancellation_case("failure-removal");
    }

    #[allow(unsafe_code)]
    fn cancellation_case(mode: &str) {
        let root = FixtureDir::new();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::update::shadow::cancellation_tests::shadow_scope_child",
                "--ignored",
                "--quiet",
            ])
            .env("UPDATE_SHADOW_CLEANUP_ROOT", root.path())
            .env("UPDATE_SHADOW_CLEANUP_MODE", mode)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !root.path().join("ready").exists() {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("shadow fixture did not become ready ({mode})");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: signal only the still-live owned fixture child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("cancelled shadow fixture did not exit ({mode})");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        use std::os::unix::process::ExitStatusExt;
        assert!(
            status.signal() == Some(libc::SIGTERM) || status.code() == Some(128 + libc::SIGTERM)
        );
        assert!(
            root.path().join("removed").exists(),
            "cancelled shadow was not removed ({mode})"
        );
        assert!(
            !root.path().join("unexpected").exists(),
            "ordinary command ran after cancellation"
        );
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn shadow_scope_child() {
        let env: Environment = std::env::vars().collect();
        let root = PathBuf::from(&env["UPDATE_SHADOW_CLEANUP_ROOT"]);
        let exe = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if env["UPDATE_SHADOW_CLEANUP_MODE"] == "failure-removal" {
            use std::os::unix::fs::PermissionsExt;
            let docker = root.join("docker-fixture");
            fs::write(&docker, b"#!/bin/sh\ncd \"$UPDATE_SHADOW_CLEANUP_ROOT\" || exit 1\nif [ ! -e attempted ]; then\n  touch attempted ready\n  exec sleep 60\nfi\ntouch removed\n").unwrap();
            fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
            let mut update = Update::new(Options::parse(vec![]).unwrap());
            update.docker = docker.to_string_lossy().into_owned();
            let cleanup = Cleanup::new(
                vec![
                    update.docker.clone(),
                    "compose".into(),
                    "rm".into(),
                    "--stop".into(),
                    "--force".into(),
                    SERVICE.into(),
                ],
                env.clone(),
            )
            .unwrap();
            let _ = finish_start(
                &mut update,
                &[],
                &env,
                "fixture",
                cleanup,
                Err(UpdateError::new("fixture health failed")),
            );
            panic!("cancelled removal returned instead of exiting");
        }
        let _cleanup = Cleanup::new(
            vec![
                exe.clone(),
                "--exact".into(),
                "cli::update::shadow::cancellation_tests::shadow_remove_child".into(),
                "--ignored".into(),
            ],
            env.clone(),
        )
        .unwrap();
        if env["UPDATE_SHADOW_CLEANUP_MODE"] == "command" {
            run_cli(
                &[
                    exe,
                    "--exact".into(),
                    "cli::update::shadow::cancellation_tests::shadow_block_child".into(),
                    "--ignored".into(),
                ],
                Some(&env),
                60,
                false,
            );
        } else if env["UPDATE_SHADOW_CLEANUP_MODE"] == "delay" {
            fs::write(root.join("ready"), b"ready").unwrap();
            signals::sleep(Duration::from_secs(60));
        } else {
            // A stream that keeps making progress must still be cancellable;
            // the transport's inactivity timeout cannot bound its duration.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut update = Update::new(Options::parse(vec![]).unwrap());
            update.o.daemon_url = format!("http://{}", listener.local_addr().unwrap());
            update.o.health_retries = 30;
            update.o.health_delay_ms = 20;
            let mode = env["UPDATE_SHADOW_CLEANUP_MODE"].clone();
            if mode.starts_with("stream-") {
                let root = root.clone();
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        let mut stream = stream.unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        let mut request = Vec::new();
                        let mut byte = [0];
                        while !request.ends_with(b"\r\n\r\n") {
                            if stream.read_exact(&mut byte).is_err() {
                                return;
                            }
                            request.push(byte[0]);
                        }
                        if mode == "stream-read" && request.starts_with(b"GET /health ") {
                            let body = br#"{"status":"ok","version":"1.0.0","schema":1,"read_only":true,"ready":true,"db":"ok"}"#;
                            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                            stream.write_all(body).unwrap();
                            continue;
                        }
                        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\n ").unwrap();
                        fs::write(root.join("ready"), b"ready").unwrap();
                        while stream.write_all(b" ").is_ok() {
                            std::thread::park_timeout(Duration::from_millis(20));
                        }
                        return;
                    }
                });
            } else {
                fs::write(root.join("ready"), b"ready").unwrap();
                // Keep this listener alive through wait_health without serving.
                std::thread::spawn(move || {
                    let _listener = listener;
                    std::thread::park_timeout(Duration::from_secs(60));
                });
            }
            let _ = update.wait_health(Some("1.0.0"), Some(1), "fixture-only", true);
        }
        let mut ordinary = env.clone();
        ordinary.insert("UPDATE_SHADOW_UNEXPECTED".into(), "1".into());
        assert_eq!(
            run_cli(&_cleanup.args, Some(&ordinary), 60, false).0,
            128 + libc::SIGTERM
        );
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn shadow_remove_child() {
        let root = PathBuf::from(std::env::var_os("UPDATE_SHADOW_CLEANUP_ROOT").unwrap());
        let marker = if std::env::var_os("UPDATE_SHADOW_UNEXPECTED").is_some() {
            "unexpected"
        } else {
            "removed"
        };
        fs::write(root.join(marker), b"removed").unwrap();
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn shadow_block_child() {
        let root = PathBuf::from(std::env::var_os("UPDATE_SHADOW_CLEANUP_ROOT").unwrap());
        fs::write(root.join("ready"), b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            std::thread::park_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod retired_route_tests {
    use super::*;
    use crate::cli::update::names_retired_python_step;

    #[test]
    fn a_rust_host_is_told_it_has_nothing_to_shadow() {
        let repo = std::env::temp_dir().join(format!("pl-shadow-rust-{}", uuid::Uuid::new_v4()));
        for path in [
            "ops/docker-compose.rust-shadow.yml",
            "ops/Dockerfile.daemon-rust",
            "ops/sql/shadow_reader_role.sql",
            "rust/daemon/src/config.rs",
        ] {
            let file = repo.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "PSEUDOLIFE_READ_ONLY\n").unwrap();
        }
        let mut update = Update::new(Options::default());
        update.command_probe = Some(|args| panic!("the refusal ran docker: {args:?}"));
        let tree = seams::Tree {
            sha: "fixture".into(),
            dirty: "false".into(),
            lines: vec![],
        };
        let running = json!({"Config":{"Labels":{(engine::ENGINE_LABEL):"rust"}}});
        let refused = start(
            &mut update,
            &repo,
            &repo.join("ops"),
            &[],
            &Environment::new(),
            &tree,
            &json!({}),
            &running,
            "pg",
            "user",
            "db",
            "token",
            "0.27.0",
            100,
        )
        .unwrap_err();
        let _ = fs::remove_dir_all(&repo);
        let message = refused.message;
        assert!(!names_retired_python_step(&message), "{message}");
        assert!(
            message.contains("already runs the Rust daemon"),
            "{message}"
        );
        assert!(message.ends_with("nothing was changed"), "{message}");
    }
}
