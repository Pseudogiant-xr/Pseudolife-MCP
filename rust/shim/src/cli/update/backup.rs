use super::*;
use flate2::read::MultiGzDecoder;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader},
    time::{Duration, SystemTime},
};

const CONNECTION_FIX: &str = "cannot resolve the daemon's backup connection; set a direct PSEUDOLIFE_MCP_DATABASE_URL in its container environment naming the host, port, user and database on the selected PostgreSQL container's shared network, without PGSERVICE/service or an unmatched PGHOSTADDR/hostaddr, then retry; nothing was deployed";

pub(super) fn restore_advice(dump: &Path, state: Option<&Path>) -> String {
    let mut command = format!(
        "pseudolife-mcp restore --backup-file {}",
        seams::quote(&dump.to_string_lossy())
    );
    if let Some(state) = state {
        command.push_str(&format!(
            " --state-archive {}",
            seams::quote(&state.to_string_lossy())
        ));
    }
    command
}

fn connection_fix(_daemon: &Value) -> String {
    CONNECTION_FIX.into()
}

fn connection_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

pub(super) fn database_arg(database: &str) -> String {
    format!("dbname={}", connection_quote(database))
}

// Read only the authority fields; TLS options remain the daemon's concern.
// Keep libpq keyword quoting and URI query overrides without ever logging a DSN.
pub(crate) fn connection_fields(raw: &str) -> Option<BTreeMap<String, String>> {
    if raw.contains('\0') {
        return None;
    }
    let mut fields = BTreeMap::new();
    if raw.starts_with("postgresql://") || raw.starts_with("postgres://") {
        if raw.contains('#') {
            return None;
        }
        let (base, query) = raw.split_once('?').unwrap_or((raw, ""));
        let origin = base.parse::<tokio_postgres::Config>().ok()?;
        match origin.get_hosts() {
            [] => (),
            [tokio_postgres::config::Host::Tcp(host)] => {
                fields.insert("host".into(), host.clone());
            }
            _ => return None,
        }
        // The URI driver inserts 5432 even when libpq would use PGPORT.
        let authority = base
            .split_once("://")?
            .1
            .split('/')
            .next()?
            .rsplit('@')
            .next()?;
        let explicit_port = if authority.starts_with('[') {
            authority.split_once(']')?.1.starts_with(':')
        } else {
            authority.contains(':')
        };
        if explicit_port {
            match origin.get_ports() {
                [port] => {
                    fields.insert("port".into(), port.to_string());
                }
                _ => return None,
            }
        }
        for (key, value) in [("user", origin.get_user()), ("dbname", origin.get_dbname())] {
            if let Some(value) = value {
                fields.insert(key.into(), value.into());
            }
        }
        let decode = |value: &str| {
            if value.as_bytes().iter().enumerate().any(|(i, b)| {
                *b == b'%'
                    && (value
                        .as_bytes()
                        .get(i + 1)
                        .is_none_or(|b| !b.is_ascii_hexdigit())
                        || value
                            .as_bytes()
                            .get(i + 2)
                            .is_none_or(|b| !b.is_ascii_hexdigit()))
            }) {
                return None;
            }
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .ok()
                .map(|s| s.into_owned())
        };
        for part in query.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = part.split_once('=')?;
            fields.insert(decode(key)?, decode(value)?);
        }
        return Some(fields);
    }
    let mut input = raw.chars().peekable();
    loop {
        while input.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            input.next();
        }
        if input.peek().is_none() {
            return Some(fields);
        }
        let mut key = String::new();
        while input
            .peek()
            .is_some_and(|c| *c != '=' && !c.is_ascii_whitespace())
        {
            key.push(input.next()?);
        }
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        while input.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            input.next();
        }
        if input.next()? != '=' {
            return None;
        }
        while input.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            input.next();
        }
        let quoted = input.peek() == Some(&'\'');
        if quoted {
            input.next();
        }
        let mut value = String::new();
        let mut closed = !quoted;
        while let Some(c) = input.next() {
            if c == '\\' {
                value.push(input.next()?);
            } else if quoted && c == '\'' {
                closed = true;
                break;
            } else if !quoted && c.is_ascii_whitespace() {
                break;
            } else {
                value.push(c);
            }
        }
        if !closed || (quoted && input.peek().is_some_and(|c| !c.is_ascii_whitespace())) {
            return None;
        }
        fields.insert(key, value);
    }
}

// Compatibility for stopped-handover callers that still pin 5432 and raw dbname.
#[allow(dead_code)]
pub(super) fn connection_parts(daemon: &Value, postgres: &Value) -> Option<(String, String)> {
    let (user, db, port) = connection_details(daemon, postgres)?;
    (port == 5432 && !db.contains('=') && !db.contains("://")).then_some((user, db))
}

pub(super) fn connection_details(
    daemon: &Value,
    postgres: &Value,
) -> Option<(String, String, u16)> {
    let mut env = BTreeMap::new();
    for item in daemon["Config"]["Env"].as_array()? {
        let (key, value) = item.as_str()?.split_once('=')?;
        if env.insert(key, value).is_some() {
            return None;
        }
    }
    let get = |key| env.get(key).copied().filter(|s| !s.is_empty());
    let fields = connection_fields(get("PSEUDOLIFE_MCP_DATABASE_URL")?)?;
    let field = |key: &str| fields.get(key).map(String::as_str);
    if field("service")
        .or_else(|| get("PGSERVICE"))
        .is_some_and(|value| !value.is_empty())
    {
        return None;
    }
    let host = field("host").or_else(|| get("PGHOST")).unwrap_or("");
    let address = field("hostaddr")
        .or_else(|| get("PGHOSTADDR"))
        .unwrap_or("");
    let port = field("port")
        .or_else(|| get("PGPORT"))
        .filter(|value| !value.is_empty())
        .unwrap_or("5432")
        .parse::<u16>()
        .ok()?;
    let runtime_user = daemon["Config"]["User"].as_str().and_then(|user| {
        let name = user.split(':').next()?;
        if name.is_empty() {
            Some("root")
        } else if name.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            Some(name)
        }
    });
    let user = field("user")
        .or_else(|| get("PGUSER"))
        .filter(|value| !value.is_empty())
        .or(runtime_user)?;
    let db = field("dbname")
        .or_else(|| get("PGDATABASE"))
        .filter(|value| !value.is_empty())
        .unwrap_or(user);
    if port == 0
        || user.chars().chain(db.chars()).any(|c| c < ' ')
        || host.contains(',')
        || address.contains(',')
    {
        return None;
    }
    let daemon_networks = daemon["NetworkSettings"]["Networks"].as_object()?;
    let pg_networks = postgres["NetworkSettings"]["Networks"].as_object()?;
    let address = if address.is_empty() {
        None
    } else {
        Some(address.parse::<std::net::IpAddr>().ok()?)
    };
    let found = pg_networks
        .iter()
        .filter(|(name, _)| daemon_networks.contains_key(*name))
        .any(|(_, network)| {
            if let Some(address) = address {
                return ["IPAddress", "GlobalIPv6Address"].iter().any(|key| {
                    network[key]
                        .as_str()
                        .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
                        == Some(address)
                });
            }
            !host.is_empty()
                && (postgres["Name"]
                    .as_str()
                    .is_some_and(|n| n.trim_start_matches('/') == host)
                    || ["IPAddress", "GlobalIPv6Address"]
                        .iter()
                        .any(|key| network[key].as_str() == Some(host))
                    || ["Aliases", "DNSNames"].iter().any(|key| {
                        network[key].as_array().is_some_and(|names| {
                            names.iter().any(|name| name.as_str() == Some(host))
                        })
                    }))
        });
    found.then(|| (user.to_owned(), db.to_owned(), port))
}

pub(super) fn dump_complete(path: &Path) -> bool {
    fn check(path: &Path) -> std::io::Result<bool> {
        let mut stream = BufReader::new(MultiGzDecoder::new(File::open(path)?));
        let (mut complete, mut copy) = (false, false);
        let mut line = String::new();
        loop {
            line.clear();
            if stream.read_line(&mut line)? == 0 {
                break;
            }
            let line = line
                .trim_end_matches('\n')
                .strip_suffix('\r')
                .unwrap_or(line.trim_end_matches('\n'));
            if copy {
                if line == "\\." {
                    copy = false;
                }
            } else if line.starts_with("COPY ") && line.ends_with("FROM stdin;") {
                copy = true;
            } else if line == "-- PostgreSQL database dump complete" {
                complete = true;
            }
        }
        Ok(complete)
    }
    check(path).unwrap_or(false)
}
fn own_backup_file(path: &Path) -> Result<()> {
    own_backup_file_with(path, |source, target| fs::rename(source, target))
}
fn own_backup_file_with(
    path: &Path,
    replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    // A privileged Docker wrapper may own its copy. Stream it into a new
    // operator-owned file before accepting the backup or moving a rollback tag.
    let owned = path.with_extension(format!("owned-{}", uuid::Uuid::new_v4().simple()));
    let mut complete = false;
    let result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&owned)?;
        std::io::copy(&mut File::open(path)?, &mut output)?;
        output.sync_all()?;
        drop(output);
        complete = true;
        replace(&owned, path)
    })();
    if result.is_err() {
        if complete {
            return Err(UpdateError::usage(format!(
                "cannot replace the operator-owned backup; the complete copy is retained at {}; repair access to the backup file and directory and retry; nothing was deployed",
                owned.display()
            )));
        }
        let _ = fs::remove_file(&owned);
        return Err(UpdateError::usage(
            "cannot save an operator-owned backup; repair access to the backup file and directory and retry; nothing was deployed",
        ));
    }
    Ok(())
}
fn state_complete(path: &Path) -> bool {
    fn check(path: &Path) -> std::io::Result<()> {
        let mut decoder = MultiGzDecoder::new(File::open(path)?);
        {
            let mut archive = tar::Archive::new(&mut decoder);
            for entry in archive.entries()? {
                let mut entry = entry?;
                std::io::copy(&mut entry, &mut std::io::sink())?;
            }
        }
        // tar stops at its end marker; consume the gzip trailer too.
        std::io::copy(&mut decoder, &mut std::io::sink())?;
        Ok(())
    }
    check(path).is_ok()
}
fn backup_name(name: &str, state: bool) -> bool {
    let pattern = if state {
        r"^pseudolife_state-[0-9]{8}-[0-9]{6}\.tgz$"
    } else {
        r"^pseudolife_memory-[0-9]{8}-[0-9]{6}\.sql\.gz$"
    };
    regex::Regex::new(pattern)
        .expect("backup pattern")
        .is_match(name)
}
pub(super) fn snapshot(directory: &Path) -> BTreeMap<String, (SystemTime, u64)> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            let m = e.metadata().ok()?;
            let name = e.file_name().into_string().ok()?;
            (m.is_file() && name.starts_with("pseudolife_"))
                .then_some((name, (m.modified().ok()?, m.len())))
        })
        .collect()
}
#[cfg(test)]
pub(super) fn verify(
    directory: &Path,
    before: &BTreeMap<String, (SystemTime, u64)>,
) -> Result<Value> {
    verify_with_state(directory, before, true, true)
}
/// `offer`: the refusal offers `--no-backup`, which only update has.
fn verify_with_state(
    directory: &Path,
    before: &BTreeMap<String, (SystemTime, u64)>,
    require_state: bool,
    offer: bool,
) -> Result<Value> {
    let offer = if offer {
        ", or use --no-backup for a plain update"
    } else {
        ""
    };
    let after = snapshot(directory);
    let dumps: Vec<_> = after
        .iter()
        .filter(|(n, m)| backup_name(n, false) && before.get(*n) != Some(*m))
        .map(|(n, _)| n)
        .collect();
    if dumps.len() != 1 {
        return Err(UpdateError::new(format!(
            "cannot identify this run's bank backup; check the backup directory and retry{offer}; nothing was deployed",
        )));
    }
    let dump = directory.join(dumps[0]);
    let state_name = dumps[0]
        .replace("pseudolife_memory-", "pseudolife_state-")
        .replace(".sql.gz", ".tgz");
    let state = directory.join(&state_name);
    let state_ok = after.get(&state_name) != before.get(&state_name) && state_complete(&state);
    if !dump_complete(&dump) || (require_state && !state_ok) {
        return Err(UpdateError::new(format!(
            "the bank or required state backup is missing or incomplete; fix the backup error and retry{offer}; nothing was deployed",
        )));
    }
    Ok(json!({"dump":dump,"state_archive":if state_ok {Some(state)} else {None}}))
}
pub(super) fn rotate(directory: &Path, keep: &BTreeSet<String>) -> Vec<PathBuf> {
    let mut removed = vec![];
    for state in [false, true] {
        let mut paths: Vec<_> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| backup_name(n, state))
            })
            .collect();
        paths.sort_by(|a, b| b.cmp(a));
        for path in paths.into_iter().skip(3) {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| keep.contains(n))
            {
                continue;
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| {
                m.is_file()
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(7 * 86400))
            }) && fs::remove_file(&path).is_ok()
            {
                removed.push(path);
            }
        }
    }
    removed
}
/// The mark that this install's rollback tags carry: its Compose project and
/// its state volume.
pub(crate) fn rollback_scope(project: &str, volume: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(json!([project, volume]).to_string()))
}

/// Whether an update of the install with this `scope` made the tag. Only our
/// complete automatic timestamp counts; operator suffixes such as -keep do not.
pub(crate) fn automatic_rollback(tag: &str, scope: &str) -> bool {
    tag.split_once(&format!("-pre-update-pl-{scope}-"))
        .is_some_and(|(_, stamp)| {
            stamp.len() == 15
                && stamp.bytes().enumerate().all(|(i, byte)| {
                    if i == 8 {
                        byte == b'-'
                    } else {
                        byte.is_ascii_digit()
                    }
                })
        })
}

impl Update {
    fn rotate_after_backup(&self, directory: &Path, keep: &BTreeSet<String>) -> Vec<PathBuf> {
        if self.stopped_handover {
            vec![]
        } else {
            rotate(directory, keep)
        }
    }
    pub fn set_rollback_scope(&mut self, config: &Value, running: &Value) -> Result<()> {
        let project = config["name"].as_str().filter(|s| !s.is_empty());
        let volume = running["Mounts"]
            .as_array()
            .and_then(|mounts| mounts.iter().find(|m| m["Destination"] == "/data"))
            .and_then(|m| m["Name"].as_str())
            .filter(|s| !s.is_empty());
        let (Some(project), Some(volume)) = (project, volume) else {
            return Err(UpdateError::usage(
                "cannot identify this Compose project and its state volume for rollback retention; restore the project's named /data volume and retry; nothing was deployed",
            ));
        };
        self.rollback_scope = Some(rollback_scope(project, volume));
        Ok(())
    }
    pub fn rollback_suffix(&self) -> String {
        if !self.o.rollback_suffix.is_empty() {
            return self.o.rollback_suffix.clone();
        }
        format!(
            "pre-update-pl-{}-{}",
            self.rollback_scope
                .as_deref()
                .expect("validated rollback scope"),
            stamp()
        )
    }
    fn requires_state_backup(&self) -> bool {
        self.o.engine.is_some()
            || self.selected_engine == "rust"
            || self.defaulted_engine
            || self.o.allow_auth_change
    }
    pub(super) fn with_state_helper<T>(
        &self,
        daemon: &str,
        image: &str,
        script: &str,
        action: impl FnOnce(&str) -> Result<T>,
    ) -> Result<T> {
        // A unique owned name permits cleanup even if create times out before
        // returning its ID. Inherited mounts remain read-only and offline.
        let helper = format!("pseudolife-update-state-{}", uuid::Uuid::new_v4().simple());
        let args = [
            "create",
            "--name",
            &helper,
            "--network",
            "none",
            "--user",
            "0",
            "--volumes-from",
            &format!("{daemon}:ro"),
            "--entrypoint",
            "sh",
            image,
            "-c",
            &format!(
                "timeout --kill-after=5s 3500s sh -c {}",
                seams::quote(script)
            ),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
        let (code, _) = self.command(&args, None, 60, false);
        let result = if code == 0 {
            action(&helper)
        } else {
            Err(UpdateError::usage(
                "cannot create the stopped daemon's state helper; restore its local image and retry; nothing was deployed",
            ))
        };
        let cleanup = self
            .command(&["rm".into(), "-f".into(), helper], None, 120, false)
            .0;
        if code == 0 && cleanup != 0 {
            return Err(UpdateError::usage(
                "cannot remove the owned state helper; remove the pseudolife-update-state helper container before retrying; nothing was deployed",
            ));
        }
        result
    }
    fn verify_backup(
        &mut self,
        directory: &Path,
        before: &BTreeMap<String, (SystemTime, u64)>,
    ) -> Result<Value> {
        let backup = if self.requires_state_backup() {
            verify_with_state(directory, before, true, self.rerun_hint.is_none())?
        } else {
            verify_with_state(directory, before, false, self.rerun_hint.is_none())?
        };
        if backup["state_archive"].is_null() {
            self.warn("state archive could not be made; continuing with the complete SQL dump (the daemon may be stopped)");
        }
        self.record_backup(&backup);
        Ok(backup)
    }
    pub fn backup(&mut self, repo: Option<&Path>) -> Result<Value> {
        if self.o.no_backup {
            self.warn("skipping backup (--no-backup)");
            return Ok(json!({}));
        }
        self.record_step(record::step::BACKUP);
        if let Some(repo) = repo
            && let Some(script) = self.checkout_script(repo, "backup")
        {
            let directory = repo.join("data/backups");
            self.disk_backup(&directory, PG_CONTAINER, DAEMON_CONTAINER)?;
            let before = snapshot(&directory);
            self.step(format!(
                "backing up the bank ({})...",
                script.file_name().unwrap_or_default().to_string_lossy()
            ));
            let mut args = Self::script_argv(&script);
            args.extend([
                if script.extension().is_some_and(|s| s == "ps1") {
                    "-OutDir"
                } else {
                    "--out-dir"
                }
                .into(),
                directory.to_string_lossy().into_owned(),
            ]);
            if run_cli(&args, None, 3600, !self.o.as_json).0 != 0 {
                return Err(UpdateError::new(
                    "the backup failed; fix the backup error or use --no-backup for a plain update; nothing was deployed",
                ));
            }
            return self.verify_backup(&directory, &before);
        }
        self.builtin_backup(PG_CONTAINER, DAEMON_CONTAINER, &data_dir().join("backups"))
    }
    pub fn builtin_backup(&mut self, pg: &str, daemon: &str, directory: &Path) -> Result<Value> {
        self.record_step(record::step::BACKUP);
        // Runtime container settings remain available when the daemon is stopped.
        // The caller's Compose initialization settings cannot identify its bank.
        let running =
            engine::inspect(self, daemon).map_err(|_| UpdateError::usage(CONNECTION_FIX))?;
        let postgres = engine::inspect(self, pg).map_err(|_| UpdateError::usage(CONNECTION_FIX))?;
        let (user, db, port) = connection_details(&running, &postgres)
            .ok_or_else(|| UpdateError::usage(connection_fix(&running)))?;
        let secrets = DumpSecrets::of(&running, &postgres, &user, &db);
        self.disk_backup(directory, pg, daemon)?;
        let port = port.to_string();
        let db = database_arg(&db);
        fs::create_dir_all(directory)?;
        let stamp = stamp();
        let dump = directory.join(format!("pseudolife_memory-{stamp}.sql.gz"));
        let state = directory.join(format!("pseudolife_state-{stamp}.tgz"));
        // Never overwrite a previous backup, even when a retry starts in the
        // same second. A collision is a pre-deploy refusal.
        let part = dump.with_file_name(format!(
            "{}.part",
            dump.file_name().unwrap().to_string_lossy()
        ));
        if dump.exists() || state.exists() || part.exists() {
            return Err(UpdateError::new(
                "a backup for this timestamp already exists; retry after one second; nothing was deployed",
            ));
        }
        self.step("backing up the bank (pg_dump in the container + state volume tar)...");
        let remote = format!("/tmp/pl_backup-{stamp}.sql.gz");
        self.dump_bank(pg, &remote, &port, &user, &db, &secrets)?;
        let (code, _) = self.command(
            &[
                "cp".into(),
                format!("{pg}:{remote}"),
                part.to_string_lossy().into_owned(),
            ],
            None,
            3600,
            false,
        );
        self.docker_call(&["exec", pg, "rm", "-f", &remote]);
        if code == 0 && self.o.allow_auth_change && self.o.checkout.is_some() {
            own_backup_file(&part)?;
        }
        if code != 0 || !dump_complete(&part) {
            return Err(UpdateError::new(format!(
                "the backup is INCOMPLETE ('PostgreSQL database dump complete' missing or gzip damaged); fix the dump{}; nothing was deployed",
                self.no_backup_offer(),
            )));
        }
        fs::rename(&part, &dump)?;
        let remote = format!("/tmp/pl_state-{stamp}.tgz");
        let copied = if (self.o.allow_auth_change && self.o.checkout.is_some())
            || self.archive_with_helper
        {
            let running = engine::inspect(self, daemon)?;
            let image = running["Image"].as_str().filter(|image| !image.is_empty())
                .ok_or_else(|| UpdateError::usage("cannot identify the stopped image; restore its local image before retrying; nothing was deployed"))?;
            self.with_state_helper(
                daemon,
                image,
                &format!("tar czf {remote} -C /data ."),
                |helper| {
                    if self
                        .command(
                            &["start".into(), "-a".into(), helper.into()],
                            None,
                            3600,
                            false,
                        )
                        .0
                        != 0
                    {
                        return Ok(false);
                    }
                    Ok(self
                        .command(
                            &[
                                "cp".into(),
                                format!("{helper}:{remote}"),
                                state.to_string_lossy().into_owned(),
                            ],
                            None,
                            3600,
                            false,
                        )
                        .0
                        == 0)
                },
            )?
        } else {
            let (code, _) = self.command(
                &[
                    "exec".into(),
                    daemon.into(),
                    "timeout".into(),
                    "--kill-after=5s".into(),
                    "3500s".into(),
                    "sh".into(),
                    "-c".into(),
                    format!("tar czf {remote} -C /data ."),
                ],
                None,
                3600,
                false,
            );
            let copied = code == 0
                && self
                    .command(
                        &[
                            "cp".into(),
                            format!("{daemon}:{remote}"),
                            state.to_string_lossy().into_owned(),
                        ],
                        None,
                        3600,
                        false,
                    )
                    .0
                    == 0;
            self.docker_call(&["exec", daemon, "rm", "-f", &remote]);
            copied
        };
        if copied && self.o.allow_auth_change && self.o.checkout.is_some() {
            own_backup_file(&state)?;
        }
        let state_ok = copied && state_complete(&state);
        if !state_ok {
            if self.requires_state_backup() {
                return Err(UpdateError::new(
                    "the state volume backup is missing or incomplete; the bank dump is retained; ensure GNU timeout is installed in the daemon image, fix the backup error and retry; engine changes cannot use --no-backup; nothing was deployed",
                ));
            }
            self.warn("state archive could not be made; continuing with the complete SQL dump (the daemon may be stopped)");
        }
        self.step(format!(
            "backup: {}{}; restore with {}",
            dump.display(),
            if state_ok {
                format!(" + {}", state.file_name().unwrap().to_string_lossy())
            } else {
                String::new()
            },
            restore_advice(&dump, state_ok.then_some(state.as_path()))
        ));
        let keep = [
            dump.file_name().unwrap().to_string_lossy().into_owned(),
            state.file_name().unwrap().to_string_lossy().into_owned(),
        ]
        .into_iter()
        .collect();
        let removed = self.rotate_after_backup(directory, &keep);
        if !removed.is_empty() {
            self.step(format!(
                "rotated {} backup file(s) older than 7 days",
                removed.len()
            ));
        }
        let backup = json!({"dump":dump,"state_archive":if state_ok {Some(state)} else {None},"rotated":removed});
        self.record_backup(&backup);
        Ok(backup)
    }
    pub fn project_backup(
        &mut self,
        repo: &Path,
        pg: &str,
        daemon: &str,
        user: &str,
        db: &str,
    ) -> Result<Value> {
        let Some(script) = self.checkout_script(repo, "backup") else {
            return Err(UpdateError::usage(
                "the checkout backup script is missing; restore ops/backup.sh or ops/backup.ps1 and retry",
            ));
        };
        self.record_step(record::step::BACKUP);
        let directory = repo.join("data/backups");
        self.disk_backup(&directory, pg, daemon)?;
        let before = snapshot(&directory);
        let flags = if script.extension().is_some_and(|s| s == "ps1") {
            ["-Container", "-DaemonContainer", "-User", "-Db", "-OutDir"]
        } else {
            [
                "--container",
                "--daemon-container",
                "--user",
                "--db",
                "--out-dir",
            ]
        };
        let mut args = Self::script_argv(&script);
        for (flag, value) in flags.into_iter().zip([
            pg.to_owned(),
            daemon.to_owned(),
            user.to_owned(),
            db.to_owned(),
            directory.to_string_lossy().into_owned(),
        ]) {
            args.extend([flag.into(), value]);
        }
        self.step("backing up the bank and /data before deploying...");
        let earlier = (self.backup_job.script)();
        let code = run_cli(&args, None, 3600, !self.o.as_json).0;
        // Also when it failed: it may have got as far as its record.
        (self.backup_job.script_ran)(earlier);
        if code != 0 {
            return Err(UpdateError::new(format!(
                "the backup failed; fix the backup error{}; nothing was deployed",
                self.no_backup_offer()
            )));
        }
        self.verify_backup(&directory, &before)
    }
    pub fn checkout_script(&self, repo: &Path, stem: &str) -> Option<PathBuf> {
        let suffix = if cfg!(windows) { "ps1" } else { "sh" };
        let path = repo.join("ops").join(format!("{stem}.{suffix}"));
        path.is_file().then_some(path)
    }
    pub fn script_argv(script: &Path) -> Vec<String> {
        if script.extension().is_some_and(|s| s == "ps1") {
            vec![
                "pwsh".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-File".into(),
                script.to_string_lossy().into_owned(),
            ]
        } else {
            vec!["bash".into(), script.to_string_lossy().into_owned()]
        }
    }
    pub fn prune_rollbacks(&mut self, repository: &str) {
        self.retire_rollbacks(repository, false);
    }
    /// Removes this project's rollback tags of `repository` past the newest
    /// `--keep-rollbacks` and returns each removed tag with its image's id.
    /// The newest are those of the newest images or, `by_stamp`, those taken
    /// last: after a downgrade the two differ.
    pub(super) fn retire_rollbacks(
        &mut self,
        repository: &str,
        by_stamp: bool,
    ) -> Vec<(String, String)> {
        let mut removed = vec![];
        let Some(scope) = &self.rollback_scope else {
            self.warn("rollback-tag retention skipped: no verified project scope");
            return removed;
        };
        let (code, out) = self.docker_call(&["ps", "-q"]);
        if code != 0 {
            self.warn("rollback-tag retention skipped: cannot inspect running containers");
            return removed;
        }
        let mut in_use = BTreeSet::new();
        let ids: Vec<_> = out.split_whitespace().collect();
        if !ids.is_empty() {
            let mut args = vec!["inspect", "--format", "{{.Image}}"];
            args.extend(ids);
            let (code, out) = self.docker_call(&args);
            if code != 0 {
                self.warn("rollback-tag retention skipped: cannot inspect running images");
                return removed;
            }
            in_use.extend(out.lines().map(str::to_owned));
        }
        let (code, out) = self.docker_call(&[
            "image",
            "ls",
            repository,
            "--format",
            "{{.Repository}}:{{.Tag}}",
        ]);
        if code != 0 {
            self.warn("rollback-tag retention failed (deploy continues)");
            return removed;
        }
        let mut candidates = vec![];
        for reference in out.lines().map(str::trim).filter(|s| {
            s.strip_prefix(&format!("{repository}:"))
                .is_some_and(|tag| automatic_rollback(tag, scope))
        }) {
            let (code, out) = self.docker_call(&[
                "image",
                "inspect",
                "--format",
                "{{.Created}}|{{.Id}}",
                reference,
            ]);
            if code == 0
                && let Some((time, id)) = out.trim().split_once('|')
            {
                // The filter above made the last 15 bytes a timestamp.
                let time = if by_stamp {
                    &reference[reference.len() - 15..]
                } else {
                    time
                };
                candidates.push((time.to_owned(), reference.to_owned(), id.to_owned()));
            }
        }
        candidates.sort_by(|a, b| b.cmp(a));
        for (_, reference, id) in candidates.into_iter().skip(self.o.keep_rollbacks) {
            if self.report.rollback["tag"] == reference
                || self.report.rollback["postgres"]["tag"] == reference
            {
                continue;
            }
            if in_use.contains(&id) {
                self.step(format!(
                    "rollback retention: keeping {reference} (image in use by a running container)"
                ));
                continue;
            }
            if self.docker_call(&["rmi", &reference]).0 != 0 {
                self.warn(format!(
                    "rollback retention: docker rmi {reference} failed; leaving it"
                ));
            } else {
                removed.push((reference, id));
            }
        }
        removed
    }
    pub fn prune_cache(&mut self, repo: Option<&Path>) {
        if self.o.no_cache_prune {
            return;
        }
        let code = if let Some(repo) = repo
            && let Some(script) = self.checkout_script(repo, "prune-build-cache")
        {
            let mut args = Self::script_argv(&script);
            args.extend([
                if script.extension().is_some_and(|s| s == "ps1") {
                    "-MaxAgeHours"
                } else {
                    "--max-age-hours"
                }
                .into(),
                self.o.keep_cache_hours.to_string(),
            ]);
            run_cli(&args, None, 1800, !self.o.as_json).0
        } else {
            self.command(
                &[
                    "builder".into(),
                    "prune".into(),
                    "-f".into(),
                    "--filter".into(),
                    format!("until={}h", self.o.keep_cache_hours),
                ],
                None,
                1800,
                false,
            )
            .0
        };
        if code != 0 {
            self.warn("build-cache retention failed (deploy already succeeded)");
        }
    }
}

#[cfg(all(test, unix))]
mod stopped_backup_ownership_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn stopped_backup_copy_is_private_and_owned_by_the_operator() {
        let directory =
            std::env::temp_dir().join(format!("pseudolife-backup-owner-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.sql.gz.part");
        fs::write(&path, b"fixture backup").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let original = fs::metadata(&path).unwrap().ino();
        own_backup_file(&path).unwrap();
        let accepted = fs::metadata(&path).unwrap();
        assert_ne!(accepted.ino(), original);
        assert_eq!(accepted.uid(), fs::metadata(&directory).unwrap().uid());
        assert_eq!(accepted.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&path).unwrap(), b"fixture backup");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(directory).unwrap();
    }
}

/// The in-container deadline of the dump. Docker exec children run in the
/// container, outside the host's process group or job, so their own deadline
/// expires before the host CLI's 3600-second one, with a bounded forced-kill
/// grace.
const DUMP_LIMIT_SECONDS: u64 = 3500;
/// The host CLI's deadline for the whole `docker exec`.
const DUMP_HOST_LIMIT_SECONDS: u64 = 3600;

/// The values a failed dump's output must never show: the password in the
/// daemon's connection string (raw and percent-decoded), the string itself,
/// and `PGPASSWORD` / `POSTGRES_PASSWORD` from either container. The role and
/// database names are kept readable even where a password is part of them,
/// as the default install's `pseudolife` is of `pseudolife_memory`, since the
/// failure is often about exactly those names.
pub(super) struct DumpSecrets {
    values: Vec<String>,
    names: Vec<String>,
}

impl DumpSecrets {
    pub(super) fn of(daemon: &Value, postgres: &Value, user: &str, database: &str) -> Self {
        let mut values = Vec::new();
        for container in [daemon, postgres] {
            for item in container["Config"]["Env"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let Some((key, value)) = item.split_once('=') else {
                    continue;
                };
                if key == "PSEUDOLIFE_MCP_DATABASE_URL" {
                    values.push(value.to_owned());
                    values.extend(crate::cli::test_login::userinfo_tokens(Some(value)));
                    if let Some(password) =
                        connection_fields(value).and_then(|fields| fields.get("password").cloned())
                    {
                        values.push(password);
                    }
                } else if matches!(key, "PGPASSWORD" | "POSTGRES_PASSWORD") {
                    values.push(value.to_owned());
                }
            }
        }
        values.retain(|value| !value.is_empty());
        values.sort_by_key(|value| std::cmp::Reverse(value.chars().count()));
        values.dedup();
        let mut names: Vec<String> = [user, database]
            .into_iter()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        names.sort_by_key(|name| std::cmp::Reverse(name.chars().count()));
        names.dedup();
        Self { values, names }
    }

    /// `text` with every known secret, and anything shaped like a password
    /// or a URL's credentials, replaced by `***`.
    fn redact(&self, text: &str) -> String {
        // Control characters never reach the message (`output_tail` flattens
        // them), so they mark the protected names without colliding.
        let in_name = |value: &str| self.names.iter().any(|name| name.contains(value));
        let mut text = text.replace('\u{1}', " ");
        // A secret that is not part of a name goes first, so protecting a
        // name inside it cannot hide it.
        for value in self.values.iter().filter(|value| !in_name(value)) {
            text = text.replace(value.as_str(), "***");
        }
        for (index, name) in self.names.iter().enumerate() {
            text = text.replace(name.as_str(), &format!("\u{1}{index}\u{1}"));
        }
        for value in self.values.iter().filter(|value| in_name(value)) {
            text = text.replace(value.as_str(), "***");
        }
        let mut text = crate::cli::test_login::redacted(&text, None);
        for (index, name) in self.names.iter().enumerate() {
            text = text.replace(&format!("\u{1}{index}\u{1}"), name);
        }
        text
    }
}

/// The last lines of a failed dump's output, redacted first so no cut can
/// leave half a secret the patterns miss, then bounded in lines and
/// characters.
fn output_tail(output: &str, secrets: &DumpSecrets) -> String {
    const LINES: usize = 5;
    const CHARS: usize = 600;
    let redacted = secrets.redact(output);
    let lines: Vec<String> = redacted
        .lines()
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(LINES)..].join(" / ");
    let count = tail.chars().count();
    if count > CHARS {
        format!(
            "...{}",
            tail.chars().skip(count - CHARS).collect::<String>()
        )
    } else {
        tail
    }
}

/// What the update's own command runner answers, with exit status 1, when
/// Docker could not be started, contained or read on this host.
const HOST_RUNNER_FAILURES: [&str; 6] = [
    "missing executable",
    "cannot start the requested command",
    "cannot contain the requested command",
    "cannot release completed command helpers",
    "cannot install command cancellation handlers",
    "command failed",
];

/// Why the dump failed and what to do, from the exit status of
/// `docker exec <pg> timeout ... sh -c <pg_dump>` and its output. GNU
/// `timeout` exits 124 when the limit passed, 137 after its forced kill (also
/// the status of a kill for lack of memory), 125 when it failed itself, and
/// 126 or 127 when a program could not be run or found (Docker answers one of
/// the two when `timeout` itself is missing, and also 126 when it could not
/// start the exec at all; `sh` answers 127 when `pg_dump` is missing);
/// otherwise the status is the dump's own. The host's command runner answers
/// with its own fixed lines when Docker could not be run or waited for.
/// `--no-backup` is not offered: engine changes and legacy imports refuse it.
fn dump_failure(pg: &str, code: i32, output: &str, secrets: &DumpSecrets) -> String {
    let logs = format!("check `docker logs {pg}` for the cause, then retry");
    let output = output.trim();
    let (cause, fix, show_output) = match (code, output) {
        (1, "command timed out") => (
            format!(
                "docker exec of pg_dump did not return within the update's {DUMP_HOST_LIMIT_SECONDS}-second limit, although the dump inside the container is limited to {DUMP_LIMIT_SECONDS} seconds"
            ),
            format!("check that Docker and the {pg} container respond, then retry"),
            false,
        ),
        (_, "command interrupted") => (
            "the dump was interrupted by a signal to the update".to_owned(),
            "retry when the update can run to the end".to_owned(),
            false,
        ),
        (1, runner) if HOST_RUNNER_FAILURES.contains(&runner) => (
            format!("docker could not be run or waited for on this host ({runner})"),
            "check that the docker command works on this host, then retry".to_owned(),
            false,
        ),
        (124, _) => (
            format!(
                "pg_dump did not finish within its {DUMP_LIMIT_SECONDS}-second limit inside the PostgreSQL container and was stopped"
            ),
            "find what slows the dump (a busy or slow disk, a very large bank, a lock held by another session), then retry".to_owned(),
            true,
        ),
        (137, _) => (
            format!(
                "pg_dump was killed inside the PostgreSQL container (exit 137): it either ran past its {DUMP_LIMIT_SECONDS}-second limit and ignored the stop, or the container ran out of memory"
            ),
            "check the PostgreSQL container's memory limit and how long a dump takes, then retry".to_owned(),
            true,
        ),
        (125, _) => (
            "GNU timeout, which bounds the dump, failed inside the PostgreSQL container (exit 125)".to_owned(),
            String::new(),
            true,
        ),
        (126, _) => (
            "Docker could not start the dump in the PostgreSQL container, or a program it needs (timeout, sh or pg_dump) is there but could not be run (exit 126)".to_owned(),
            String::new(),
            true,
        ),
        (127, _) => (
            "a program the dump needs (GNU timeout, sh or pg_dump) was not found in the PostgreSQL container (exit 127)".to_owned(),
            "run the bank on a PostgreSQL image that has pg_dump and GNU timeout (coreutils), then retry".to_owned(),
            true,
        ),
        (code, _) => (
            format!("the dump in the PostgreSQL container failed with exit status {code}"),
            String::new(),
            true,
        ),
    };
    let tail = if show_output {
        output_tail(output, secrets)
    } else {
        String::new()
    };
    let (shown, fix) = match (tail.is_empty(), fix.is_empty()) {
        (true, true) => (String::new(), logs),
        (true, false) => (String::new(), fix),
        (false, true) => (
            format!(". Its last output: {tail}"),
            "fix what that output names, then retry".to_owned(),
        ),
        (false, false) => (format!(". Its last output: {tail}"), fix),
    };
    format!(
        "the pre-update backup failed: {cause}{shown}. To continue, {fix}; nothing was deployed"
    )
}

impl Update {
    /// Dumps the bank to `remote` inside the PostgreSQL container. A failure
    /// removes the partial file and says why, with the redacted end of what
    /// the dump printed.
    pub(super) fn dump_bank(
        &self,
        pg: &str,
        remote: &str,
        port: &str,
        user: &str,
        db: &str,
        secrets: &DumpSecrets,
    ) -> Result<()> {
        let sql = format!(
            "unset PGHOSTADDR PGSERVICE PGSERVICEFILE; pg_dump -h /var/run/postgresql -p \"$1\" -U \"$2\" -d \"$3\" -Z9 > {}",
            seams::quote(remote)
        );
        let limit = format!("{DUMP_LIMIT_SECONDS}s");
        let (code, output) = self.command(
            &[
                "exec",
                pg,
                "timeout",
                "--kill-after=5s",
                &limit,
                "sh",
                "-c",
                &sql,
                "sh",
                port,
                user,
                db,
            ]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
            None,
            DUMP_HOST_LIMIT_SECONDS,
            false,
        );
        if code != 0 {
            self.docker_call(&["exec", pg, "rm", "-f", remote]);
            self.quoted
                .replace(Some(output_tail(output.trim(), secrets)));
            return Err(UpdateError::new(dump_failure(pg, code, &output, secrets)));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "backup_dump_tests.rs"]
mod dump_tests;

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn restore_advice_keeps_the_complete_state_pair() {
        let dump = Path::new("backup dir/bank.sql.gz");
        let state = Path::new("backup dir/state.tgz");
        let advice = restore_advice(dump, Some(state));
        assert!(advice.contains("--state-archive"));
        assert!(advice.contains(&seams::quote(&state.to_string_lossy())));
    }

    #[test]
    fn restore_advice_without_state_keeps_a_quoted_dump() {
        let dump = Path::new("backup dir/bank.sql.gz");
        let advice = restore_advice(dump, None);
        assert!(advice.contains(&seams::quote(&dump.to_string_lossy())));
        assert!(!advice.contains("--state-archive"));
    }

    #[test]
    fn explicit_empty_address_does_not_inherit_a_different_server() {
        let (daemon, mut pg) = fixture(
            "host=external-db hostaddr='' user=owner dbname=bank",
            &["PGHOSTADDR=10.0.0.2"],
        );
        pg["NetworkSettings"]["Networks"]["bank"]["IPAddress"] = json!("10.0.0.2");
        assert!(connection_details(&daemon, &pg).is_none());
        let (daemon, pg) = fixture("host='' user=owner dbname=bank", &["PGHOST=pseudolife-pg"]);
        assert!(connection_details(&daemon, &pg).is_none());
    }

    #[test]
    fn explicit_empty_identity_fields_use_defaults_without_environment_fallback() {
        for (dsn, env, user, db, port) in [
            (
                "host=pseudolife-pg user='' dbname=bank",
                vec!["PGUSER=ambient"],
                "runtime_user",
                "bank",
                5432,
            ),
            (
                "host=pseudolife-pg user=owner dbname=''",
                vec!["PGDATABASE=ambient"],
                "owner",
                "owner",
                5432,
            ),
            (
                "host=pseudolife-pg user=owner dbname=bank port=''",
                vec!["PGPORT=6543"],
                "owner",
                "bank",
                5432,
            ),
            (
                "host=pseudolife-pg user=owner dbname=bank service=''",
                vec!["PGSERVICE=opaque"],
                "owner",
                "bank",
                5432,
            ),
        ] {
            let (mut daemon, pg) = fixture(dsn, &env);
            daemon["Config"]["User"] = json!("runtime_user");
            assert_eq!(
                connection_details(&daemon, &pg),
                Some((user.into(), db.into(), port))
            );
        }
    }

    fn fixture(dsn: &str, extra: &[&str]) -> (Value, Value) {
        let mut env = vec![format!("PSEUDOLIFE_MCP_DATABASE_URL={dsn}")];
        env.extend(extra.iter().map(|v| v.to_string()));
        (
            json!({"Config":{"Env":env}, "State":{"Running":false},
            "NetworkSettings":{"Networks":{"bank":{}}}}),
            json!({"Name":"/fixture-pg", "Config":{"Env":["POSTGRES_USER=wrong","POSTGRES_DB=wrong"]},
            "NetworkSettings":{"Networks":{"bank":{"Aliases":["pseudolife-pg"]}}}}),
        )
    }

    #[test]
    fn backup_connection_uses_runtime_authority_and_libpq_defaults() {
        for (dsn, extra, user, db) in [
            (
                "postgresql://custom@pseudolife-pg/bank?port=5432",
                vec!["PGPORT=9999"],
                "custom",
                "bank",
            ),
            (
                "user=custom dbname=bank",
                vec!["PGHOST=pseudolife-pg"],
                "custom",
                "bank",
            ),
            (
                "postgresql://custom@/bank",
                vec!["PGHOST=pseudolife-pg"],
                "custom",
                "bank",
            ),
            (
                "postgresql://custom@pseudolife-pg:5432/bank",
                vec!["PGPORT=9999"],
                "custom",
                "bank",
            ),
            (
                "postgresql://custom@pseudolife-pg/bank?sslmode=verify-full&sslrootcert=/fixture/root.pem",
                vec![],
                "custom",
                "bank",
            ),
            (
                "host=pseudolife-pg user=custom dbname=bank sslmode=verify-full sslrootcert=/fixture/root.pem",
                vec![],
                "custom",
                "bank",
            ),
            (
                "postgresql://custom:fixture@pseudolife-pg/custom_bank",
                vec![],
                "custom",
                "custom_bank",
            ),
            (
                "postgresql://pseudolife:fixture@pseudolife-pg/pseudolife_memory",
                vec![],
                "pseudolife",
                "pseudolife_memory",
            ),
            (
                "postgresql://custom:fixture@pseudolife-pg",
                vec![],
                "custom",
                "custom",
            ),
            (
                "postgresql://custom:fixture@pseudolife-pg",
                vec!["PGDATABASE=runtime_bank"],
                "custom",
                "runtime_bank",
            ),
            (
                "host=pseudolife-pg user=custom dbname='bank with spaces' password=fixture",
                vec![],
                "custom",
                "bank with spaces",
            ),
            (
                "postgresql://pseudolife-pg",
                vec!["PGUSER=runtime_user"],
                "runtime_user",
                "runtime_user",
            ),
            (
                "postgresql://custom:fixture@pseudolife-pg/wrong?dbname=actual",
                vec![],
                "custom",
                "actual",
            ),
        ] {
            let (daemon, pg) = fixture(dsn, &extra);
            assert_eq!(
                connection_parts(&daemon, &pg),
                Some((user.into(), db.into()))
            );
        }
    }

    #[test]
    fn backup_connection_refuses_opaque_or_foreign_targets() {
        for (dsn, extra) in [
            ("", vec![]),
            ("service=opaque", vec![]),
            (
                "host=pseudolife-pg hostaddr=10.0.0.2 user=custom dbname=bank",
                vec![],
            ),
            (
                "postgresql://custom@pseudolife-pg/bank?hostaddr=10.0.0.2",
                vec![],
            ),
            ("invalid fixture", vec![]),
            ("postgresql://custom@elsewhere/bank", vec![]),
            (
                "postgresql://custom@pseudolife-pg/bank",
                vec!["PGSERVICE=opaque"],
            ),
            (
                "postgresql://custom@pseudolife-pg/bank",
                vec!["PGHOSTADDR=10.0.0.1"],
            ),
            ("postgresql://pseudolife-pg/bank", vec![]),
            (
                "host=pseudolife-pg user=custom dbname='host=elsewhere'",
                vec![],
            ),
            ("postgresql://custom@pseudolife-pg:9999/bank", vec![]),
            (
                "postgresql://custom@pseudolife-pg/bank",
                vec!["PGPORT=9999"],
            ),
        ] {
            let (daemon, pg) = fixture(dsn, &extra);
            assert!(connection_parts(&daemon, &pg).is_none());
        }
    }
    #[test]
    fn backup_details_preserve_nondefault_ports_and_literal_selectors() {
        for (dsn, extra, user, db, port) in [
            (
                "postgresql://custom@pseudolife-pg:6543/bank",
                vec!["PGPORT=7654"],
                "custom",
                "bank",
                6543,
            ),
            (
                "postgresql://custom@pseudolife-pg/bank",
                vec!["PGPORT=6543"],
                "custom",
                "bank",
                6543,
            ),
            (
                "host=pseudolife-pg user=custom dbname='host=elsewhere'",
                vec![],
                "custom",
                "host=elsewhere",
                5432,
            ),
            (
                "postgresql://custom@pseudolife-pg/postgresql%3A%2F%2Felsewhere",
                vec![],
                "custom",
                "postgresql://elsewhere",
                5432,
            ),
            (
                "host=pseudolife-pg user=custom dbname='bank with spaces'",
                vec![],
                "custom",
                "bank with spaces",
                5432,
            ),
            (
                "host=pseudolife-pg user=custom dbname='bank\\'quote'",
                vec![],
                "custom",
                "bank'quote",
                5432,
            ),
            (
                "postgresql://",
                vec!["PGHOST=pseudolife-pg", "PGUSER=runtime"],
                "runtime",
                "runtime",
                5432,
            ),
        ] {
            let (daemon, pg) = fixture(dsn, &extra);
            assert_eq!(
                connection_details(&daemon, &pg),
                Some((user.into(), db.into(), port)),
                "runtime case {dsn}"
            );
        }
    }

    #[test]
    fn backup_details_match_hostaddr_only_on_the_shared_container_network() {
        for source in [
            "host=pseudolife-pg user=custom hostaddr=10.0.0.2",
            "host=pseudolife-pg user=custom",
        ] {
            let (mut daemon, mut pg) = fixture(source, &[]);
            if !source.contains("hostaddr") {
                daemon["Config"]["Env"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("PGHOSTADDR=10.0.0.2"));
            }
            pg["NetworkSettings"]["Networks"]["bank"]["IPAddress"] = json!("10.0.0.2");
            assert_eq!(
                connection_details(&daemon, &pg),
                Some(("custom".into(), "custom".into(), 5432))
            );
            pg["NetworkSettings"]["Networks"]["bank"]["IPAddress"] = json!("10.0.0.3");
            assert!(connection_details(&daemon, &pg).is_none());
            pg["NetworkSettings"]["Networks"] = json!({"other":{"IPAddress":"10.0.0.2"}});
            assert!(connection_details(&daemon, &pg).is_none());
        }
    }

    #[test]
    fn backup_details_use_daemon_os_role_defaults_not_cluster_init() {
        for (configured, expected) in [("worker", "worker"), ("", "root")] {
            let (mut daemon, pg) = fixture("host=pseudolife-pg", &[]);
            daemon["Config"]["User"] = json!(configured);
            assert_eq!(
                connection_details(&daemon, &pg),
                Some((expected.into(), expected.into(), 5432))
            );
        }
    }

    #[test]
    fn backup_database_argument_keeps_conninfo_shaped_names_literal() {
        for db in [
            "host=elsewhere",
            "postgresql://elsewhere",
            "bank with spaces",
            "bank'quote",
            "bank\\slash",
        ] {
            let parsed = database_arg(db).parse::<tokio_postgres::Config>().unwrap();
            assert_eq!(parsed.get_dbname(), Some(db));
            assert!(parsed.get_hosts().is_empty());
        }
    }

    #[test]
    fn backup_details_refuse_multihost_and_unknown_numeric_runtime_users() {
        for dsn in [
            "host=pseudolife-pg,elsewhere user=custom",
            "host=pseudolife-pg user=custom port=5432,6543",
            "host=pseudolife-pg service=opaque",
        ] {
            let (daemon, pg) = fixture(dsn, &[]);
            assert!(connection_details(&daemon, &pg).is_none());
        }
        let (mut daemon, pg) = fixture("host=pseudolife-pg", &[]);
        daemon["Config"]["User"] = json!("1000:1000");
        assert!(connection_details(&daemon, &pg).is_none());
    }

    #[test]
    fn backup_details_reject_file_mode_despite_ambient_libpq_defaults() {
        for absent in [false, true] {
            let (mut daemon, pg) = fixture(
                "",
                &[
                    "PGHOST=pseudolife-pg",
                    "PGUSER=ambient_role",
                    "PGDATABASE=ambient_bank",
                ],
            );
            daemon["Config"]["User"] = json!("misleading_role");
            if absent {
                daemon["Config"]["Env"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|item| {
                        !item
                            .as_str()
                            .unwrap()
                            .starts_with("PSEUDOLIFE_MCP_DATABASE_URL=")
                    });
            }
            assert!(connection_details(&daemon, &pg).is_none());
        }
    }
}

#[cfg(test)]
mod handover_review_tests {
    use super::*;
    #[test]
    fn backup_refusals_offer_no_backup_only_to_update() {
        // The installer (issue #2363) has no --no-backup: its refusals must
        // not offer one, and update's stay as they were.
        let directory =
            seams::temp_root().join(format!("pl-offer-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&directory).unwrap();
        let before = snapshot(&directory);
        let update = verify_with_state(&directory, &before, false, true)
            .unwrap_err()
            .message;
        assert_eq!(
            update,
            "cannot identify this run's bank backup; check the backup directory and retry, or use --no-backup for a plain update; nothing was deployed"
        );
        let installer = verify_with_state(&directory, &before, false, false)
            .unwrap_err()
            .message;
        assert_eq!(
            installer,
            "cannot identify this run's bank backup; check the backup directory and retry; nothing was deployed"
        );
        let mut u = Update::new(Options::default());
        assert_eq!(
            u.no_backup_offer(),
            " or use --no-backup for a plain update"
        );
        u.rerun_hint = Some("the installer");
        assert_eq!(u.no_backup_offer(), "");
        let _ = fs::remove_dir_all(&directory);
    }
    #[test]
    fn review_failed_backup_replace_retains_both_complete_copies() {
        let directory =
            std::env::temp_dir().join(format!("pseudolife-backup-copy-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.sql.gz.part");
        fs::write(&path, b"complete fixture backup").unwrap();
        let mut replacement = None;
        let result = own_backup_file_with(&path, |source, _| {
            replacement = Some(source.to_owned());
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        let original = fs::read(&path).ok();
        let copied = fs::read(replacement.unwrap()).ok();
        fs::remove_dir_all(&directory).unwrap();
        assert!(result.is_err());
        assert_eq!(
            original.as_deref(),
            Some(b"complete fixture backup".as_slice())
        );
        assert_eq!(copied, original);
    }

    #[test]
    fn review_stopped_handover_never_rotates_older_backups() {
        let directory =
            std::env::temp_dir().join(format!("pseudolife-backup-retain-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        for stamp in 1..=4 {
            for (prefix, suffix) in [("pseudolife_memory", "sql.gz"), ("pseudolife_state", "tgz")] {
                let path = directory.join(format!("{prefix}-20000101-00000{stamp}.{suffix}"));
                let file = File::create(path).unwrap();
                file.set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
                    .unwrap();
            }
        }
        let mut update = Update::new(Options::default());
        update.stopped_handover = true;
        let removed = update.rotate_after_backup(&directory, &BTreeSet::new());
        let remaining = fs::read_dir(&directory).unwrap().count();
        update.stopped_handover = false;
        let ordinary_removed = update
            .rotate_after_backup(&directory, &BTreeSet::new())
            .len();
        fs::remove_dir_all(&directory).unwrap();
        assert!(removed.is_empty());
        assert_eq!(remaining, 8);
        assert_eq!(ordinary_removed, 2);
    }
}
