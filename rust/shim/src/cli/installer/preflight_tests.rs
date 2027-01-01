//! The cases of ops/preflight.py's tests (tests/test_installer_resources.py,
//! tests/test_installer_lite.py, tests/test_installer_clone_authority.py),
//! run against the native check with the same fake Docker those tests use,
//! then the native pieces, the #1905 port cases among them.
use super::*;
use crate::cli::restore_cli::keeper;
use serde_json::json;
use std::cell::{Cell, RefCell};

const BEGIN_LINE: &str = BEGIN;
const END_LINE: &str = END;
/// How the lite-bank refusal opens: the tests below tell it from the port
/// check's own refusal by this.
const LITE_REFUSED: &str = "An initialized lite bank exists at";

struct Fake {
    root: PathBuf,
    home: PathBuf,
    containers: Vec<Value>,
    volumes: Vec<String>,
    /// Ports a service listens on.
    busy: BTreeSet<u16>,
    /// Ports that cannot be bound while no service answers on them.
    unbindable: BTreeSet<u16>,
    start: Instant,
    elapsed: Cell<Duration>,
    changes: BTreeMap<u16, (Duration, PortUse)>,
    probe_time: Duration,
    stack_after_wait: Option<bool>,
    refresh_time: Duration,
    /// A checked port answered by the real host on another port (the tests
    /// cannot use the real 8765 and 5433).
    real: BTreeMap<u16, u16>,
    env: BTreeMap<String, String>,
    calls: RefCell<Vec<Vec<String>>>,
    warnings: RefCell<Vec<String>>,
    docker_fails: bool,
}

impl Fake {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("preflight-fake-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(root.join("ops")).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self {
            root,
            home,
            containers: vec![],
            volumes: vec![],
            busy: BTreeSet::new(),
            unbindable: BTreeSet::new(),
            start: Instant::now(),
            elapsed: Cell::default(),
            changes: BTreeMap::new(),
            probe_time: Duration::ZERO,
            stack_after_wait: None,
            refresh_time: Duration::ZERO,
            real: BTreeMap::new(),
            env: BTreeMap::new(),
            calls: RefCell::new(vec![]),
            warnings: RefCell::new(vec![]),
            docker_fails: false,
        }
    }
    fn env_file(&self) -> PathBuf {
        self.root.join("ops/.env")
    }
    fn write_env(&self, text: &str) {
        std::fs::write(self.env_file(), text).unwrap();
    }
    fn check(&self) -> Result<()> {
        check(self, &self.root, &self.env_file())
    }
    fn refused(&self) -> String {
        match self.check() {
            Err(Refusal(message)) => message,
            Ok(()) => panic!("the check passed"),
        }
    }
    /// The fake Compose resolution of the resources fixture: single quotes
    /// are literal, anything else has its double quotes stripped and $VAR /
    /// ${VAR} substituted from the environment (unknown names stay).
    fn compose(&self, source: &Path) -> String {
        let text = std::fs::read_to_string(source).unwrap_or_default();
        let text = text.trim_start_matches('\u{feff}');
        let mut resolved: Vec<(String, String)> = vec![];
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if !FIELDS.contains(&key) {
                continue;
            }
            let value = if let Some(rest) = value.strip_prefix('\'') {
                rest.trim_end_matches('\'')
                    .trim_start_matches('\'')
                    .to_owned()
            } else {
                self.substitute(value.trim_matches('"'))
            };
            resolved.retain(|(k, _)| k != key);
            resolved.push((key.to_owned(), value));
        }
        resolved
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn substitute(&self, value: &str) -> String {
        let mut out = String::new();
        let mut rest = value;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            if let Some(braced) = after.strip_prefix('{')
                && let Some(end) = braced.find('}')
            {
                let name = &braced[..end];
                match self.env.get(name) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&format!("${{{name}}}")),
                }
                rest = &braced[end + 1..];
                continue;
            }
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            let name = &after[..end];
            if name.is_empty() {
                out.push('$');
            } else {
                match self.env.get(name) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&format!("${name}")),
                }
            }
            rest = &after[end..];
        }
        out.push_str(rest);
        out
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Host for Fake {
    fn docker(&self, args: &[&str], input: Option<&str>, failure: Option<&str>) -> Result<String> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|a| (*a).to_owned()).collect());
        if self.docker_fails {
            return refuse(failure.unwrap_or(DOCKER_UNSAFE));
        }
        if args.starts_with(&["ps", "-a"]) && !self.elapsed.get().is_zero() {
            self.elapsed.set(self.elapsed.get() + self.refresh_time);
        }
        Ok(match args {
            ["ps", "-a", ..] if self.stack_after_wait == Some(self.elapsed.get().is_zero()) => {
                String::new()
            }
            ["ps", "-a", ..] => self
                .containers
                .iter()
                .map(|c| c["Id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join("\n"),
            ["inspect", ..] => serde_json::to_string(&self.containers).unwrap(),
            ["volume", "ls", ..] => self.volumes.join("\n"),
            ["compose", ..] => {
                let at = args.iter().position(|a| *a == "--env-file").unwrap();
                self.compose(Path::new(args[at + 1]))
            }
            ["exec", "-i", id, ..] => {
                let c = self.containers.iter().find(|c| c["Id"] == *id).unwrap();
                let initial = c["Config"]["Env"][0]
                    .as_str()
                    .unwrap()
                    .split_once('=')
                    .unwrap()
                    .1
                    .to_owned();
                let actual = c["_fixture_actual_password"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or(initial);
                if input != Some(actual.as_str()) {
                    return refuse(failure.unwrap_or(DOCKER_UNSAFE));
                }
                String::new()
            }
            other => panic!("unexpected Docker operation: {other:?}"),
        })
    }
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }
    fn sleep(&self, duration: Duration) {
        assert!(!duration.is_zero());
        self.elapsed.set(self.elapsed.get() + duration);
        assert!(self.elapsed.get() <= Duration::from_secs(70));
    }
    fn port_use(&self, port: u16) -> PortUse {
        assert!(self.elapsed.get() < Duration::from_secs(70), "late probe");
        if let Some(&(after, usage)) = self.changes.get(&port)
            && self.elapsed.get() >= after
        {
            return usage;
        }
        if let Some(real) = self.real.get(&port) {
            return RealHost::default().port_use(*real);
        }
        if self.busy.contains(&port) {
            PortUse::Listener
        } else if self.unbindable.contains(&port) {
            self.elapsed.set(self.elapsed.get() + self.probe_time);
            PortUse::Unbindable
        } else {
            PortUse::Free
        }
    }
    fn file_text(&self, path: &Path) -> Option<String> {
        RealHost::default().file_text(path)
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn same_path(&self, first: &Path, second: &Path) -> bool {
        RealHost::default().same_path(first, second)
    }
    fn var(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn home(&self) -> PathBuf {
        self.home.clone()
    }
    fn warn(&self, line: &str) {
        self.warnings.borrow_mut().push(line.to_owned());
    }
}

/// The resources fixture's `container()`.
fn container(name: &str, project: &str, running: bool, volume: &str, password: &str) -> Value {
    json!({"Id": format!("fixture-{name}"), "Name": format!("/pseudolife-mcp-{name}"),
           "Config": {"Labels": {"com.docker.compose.project": project},
                      "Env": [format!("POSTGRES_PASSWORD={password}")]},
           "State": {"Running": running},
           "Mounts": [{"Type": "volume", "Name": volume}],
           "NetworkSettings": {"Networks": {"pseudolife-mcp_default": {"IPAddress": "10.0.0.2"}},
                               "Ports": {"8765/tcp": [{"HostPort": "8765"}]}}})
}
fn ours(name: &str) -> Value {
    container(
        name,
        "pseudolife-mcp",
        true,
        "pseudolife-mcp-bank",
        "fixture-password",
    )
}

// -- tests/test_installer_resources.py ----------------------------------------

#[test]
fn foreign_containers_including_stopped_are_refused_without_changes() {
    for name in ["daemon", "postgres", "extractor", "other"] {
        for project in ["user-stack", ""] {
            let mut fake = Fake::new();
            fake.write_env("# keep exactly\r\n");
            fake.containers.push(container(
                name,
                project,
                false,
                "pseudolife-mcp-bank",
                "fixture-password",
            ));
            assert!(
                fake.refused().contains("Use that stack's own compose file"),
                "{name} {project}"
            );
            assert_eq!(
                std::fs::read(fake.env_file()).unwrap(),
                b"# keep exactly\r\n"
            );
            assert!(
                fake.calls
                    .borrow()
                    .iter()
                    .all(|c| ["ps", "inspect", "volume", "compose"].contains(&c[0].as_str()))
            );
        }
    }
}

#[test]
fn unrecorded_volume_requires_original_env_even_if_password_would_match() {
    for volume in ["pseudolife-mcp-bank", "pseudolife-mcp-state"] {
        let mut fake = Fake::new();
        fake.volumes.push(volume.into());
        assert!(fake.refused().contains("Restore the original ops/.env"));
        assert!(!fake.env_file().exists());
    }
}

#[test]
fn busy_port_is_a_refusal_not_a_warning() {
    for port in [8765, 5433] {
        let mut fake = Fake::new();
        fake.busy.insert(port);
        assert!(fake.refused().contains(&format!(
            "Stop or reconfigure the service listening on {port}"
        )));
    }
}

#[test]
fn our_managed_install_and_its_own_bound_port_are_allowed() {
    let mut fake = Fake::new();
    fake.write_env(&format!(
        "{BEGIN_LINE}\n# extractor: sidecar\n{END_LINE}\nPOSTGRES_PASSWORD=fixture-password\n"
    ));
    fake.volumes
        .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
    fake.containers.push(ours("daemon"));
    fake.busy.insert(8765);
    fake.check().unwrap();
}

#[test]
fn our_container_name_does_not_excuse_an_unrelated_listener() {
    let mut fake = Fake::new();
    let mut c = ours("daemon");
    c["NetworkSettings"]["Ports"] = json!({});
    fake.containers.push(c);
    fake.busy.insert(8765);
    assert!(fake.refused().contains("listening on 8765"));
}

#[test]
fn only_an_ipv4_loopback_tcp_publication_can_own_the_requested_port() {
    for (protocol, address) in [("udp", "127.0.0.1"), ("tcp", "::1"), ("tcp", "10.0.0.2")] {
        let mut fake = Fake::new();
        let mut c = ours("daemon");
        c["NetworkSettings"]["Ports"] =
            json!({format!("8765/{protocol}"): [{"HostPort": "8765", "HostIp": address}]});
        fake.containers.push(c);
        fake.busy.insert(8765);
        assert!(
            fake.refused().contains("listening on 8765"),
            "{protocol} {address}"
        );
    }
}

#[test]
fn pre_rename_volumes_recorded_in_crlf_env_are_allowed() {
    let mut fake = Fake::new();
    let content = "PSEUDOLIFE_BANK_VOLUME=ops_pseudolife_pgdata\r\nPSEUDOLIFE_STATE_VOLUME=ops_pseudolife_data\r\n";
    fake.write_env(content);
    fake.volumes.extend([
        "ops_pseudolife_pgdata".into(),
        "ops_pseudolife_data".into(),
        "pseudolife-mcp-bank".into(),
    ]);
    fake.check().unwrap();
    assert_eq!(std::fs::read_to_string(fake.env_file()).unwrap(), content);
}

#[test]
fn a_pre_rename_bank_is_not_replaced_by_an_empty_default_bank() {
    let mut fake = Fake::new();
    fake.volumes.push("ops_pseudolife_pgdata".into());
    assert!(
        fake.refused()
            .contains("PSEUDOLIFE_BANK_VOLUME=ops_pseudolife_pgdata")
    );
}

#[test]
fn changed_postgres_password_refuses_before_writing_anything() {
    let mut fake = Fake::new();
    fake.write_env("POSTGRES_PASSWORD=different-fixture-password\n");
    fake.containers.push(ours("postgres"));
    let message = fake.refused();
    assert!(message.contains("Restore POSTGRES_PASSWORD"));
    assert!(!message.contains("fixture-password"));
}

#[test]
fn compose_resolved_password_allows_a_legitimate_rerun() {
    for (quoted, password) in [
        ("fixture$SAMPLE_PART", "fixtureresolved"),
        ("'fixture$$word'", "fixture$$word"),
    ] {
        let mut fake = Fake::new();
        fake.env.insert("SAMPLE_PART".into(), "resolved".into());
        fake.write_env(&format!("POSTGRES_PASSWORD={quoted}\n"));
        fake.containers.push(container(
            "postgres",
            "pseudolife-mcp",
            true,
            "pseudolife-mcp-bank",
            password,
        ));
        fake.check().unwrap();
    }
}

#[test]
fn literal_container_password_does_not_mask_compose_interpolation() {
    let mut fake = Fake::new();
    fake.env.insert("SAMPLE_PART".into(), "resolved".into());
    fake.write_env("POSTGRES_PASSWORD=fixture$SAMPLE_PART\n");
    fake.containers.push(container(
        "postgres",
        "pseudolife-mcp",
        true,
        "pseudolife-mcp-bank",
        "fixture$SAMPLE_PART",
    ));
    assert!(fake.refused().contains("Restore POSTGRES_PASSWORD"));
}

#[test]
fn valid_rotated_password_is_not_compared_to_container_initialization() {
    let mut fake = Fake::new();
    fake.write_env("POSTGRES_PASSWORD=rotated-fixture\n");
    let mut c = container(
        "postgres",
        "pseudolife-mcp",
        true,
        "pseudolife-mcp-bank",
        "old-fixture",
    );
    c["_fixture_actual_password"] = json!("rotated-fixture");
    fake.containers.push(c);
    fake.check().unwrap();
    let calls = fake.calls.borrow();
    let probe = calls.iter().find(|c| c[0] == "exec").unwrap();
    assert_eq!(probe.last().unwrap(), "10.0.0.2"); // never the initdb-trusted loopback
    assert!(!probe.join(" ").contains("rotated-fixture"));
}

#[test]
fn recorded_volume_attached_to_a_foreign_container_is_not_ours() {
    let mut fake = Fake::new();
    fake.write_env("PSEUDOLIFE_BANK_VOLUME=custom-bank\n");
    fake.volumes.push("custom-bank".into());
    let mut c = container(
        "daemon",
        "user-stack",
        true,
        "custom-bank",
        "fixture-password",
    );
    c["Name"] = json!("/user-bank");
    fake.containers.push(c);
    assert!(fake.refused().contains("attached to another stack"));
}

#[test]
fn the_container_that_keeps_the_volumes_is_no_other_stack() {
    let mut fake = Fake::new();
    fake.write_env("PSEUDOLIFE_BANK_VOLUME=custom-bank\n");
    fake.volumes.push("custom-bank".into());
    let mut c = container("keeper", "", true, "custom-bank", "fixture-password");
    c["Name"] = json!(format!("/{}", keeper::NAME));
    // Released installers have this same check and cannot be changed.
    c["Config"]["Labels"]["com.docker.compose.project"] = json!(keeper::PROJECT);
    fake.containers.push(c);
    fake.check().unwrap();
}

#[test]
fn docker_failure_is_closed_and_does_not_echo_docker_stderr() {
    let mut fake = Fake::new();
    fake.docker_fails = true;
    let message = fake.refused();
    assert!(message.contains("docker info"));
    assert!(!message.contains("fixture-secret"));
}

#[test]
fn a_host_lite_bank_outside_the_checked_places_is_left_alone() {
    // test_resource_fixture_is_independent_of_a_host_lite_bank: the check
    // only reads; a bank where the fake host does not look changes nothing.
    let fake = Fake::new();
    fake.check().unwrap();
    assert!(!fake.env_file().exists());
}

// -- tests/test_installer_lite.py ---------------------------------------------

fn lite_daemon(running: bool) -> Value {
    json!({"Id": "fixture-daemon", "Name": "/pseudolife-mcp-daemon",
           "Config": {"Labels": {"com.docker.compose.project": "pseudolife-mcp"}},
           "State": {"Running": running}, "Mounts": [],
           "NetworkSettings": {"Ports": {"8765/tcp": [{"HostPort": "8765"}]}}})
}

fn lite_fake() -> Fake {
    let mut fake = Fake::new();
    let home = fake.home.display().to_string();
    fake.env
        .insert("LOCALAPPDATA".into(), format!("{home}/AppData/Local"));
    fake.env
        .insert("XDG_DATA_HOME".into(), format!("{home}/.local/share"));
    fake
}

fn initialized_bank(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir.join("embedded_pg")).unwrap();
    std::fs::write(dir.join("embedded_pg/PG_VERSION"), "18\n").unwrap();
    std::fs::write(dir.join("embedded_pg/postmaster.pid"), "999999\n").unwrap();
    std::fs::write(dir.join("config.yaml"), "# fixture bank\n").unwrap();
    dir.to_path_buf()
}

fn first_lite_dir(fake: &Fake) -> PathBuf {
    lite_data_dirs(fake)[0].clone()
}

#[test]
fn initialized_lite_bank_refuses_before_docker_takes_the_free_port() {
    let fake = lite_fake();
    let bank = initialized_bank(&fake.home.join(".pseudolife-mcp"));
    fake.write_env("# keep this environment\n");
    let message = fake.refused();
    assert!(message.contains(LITE_REFUSED));
    assert!(message.contains(&bank.display().to_string()));
    // #2014 item 2: the backup runs with the pip release the guide installs,
    // because the native client refuses a lite bank; no step names a bare
    // `pseudolife-mcp backup` that the native client on PATH would refuse.
    assert!(!message.contains("run pseudolife-mcp backup"), "{message}");
    assert!(
        message.contains(&format!(
            "run that virtualenv's pseudolife-mcp backup --data-dir \"{}\" --out",
            bank.display()
        )) && message.contains("pip release that still opens it")
            && message.contains("0.23.x")
            && message.contains("own virtualenv")
            && message.contains("the native client refuses a lite bank"),
        "{message}"
    );
    assert!(
        message.contains(crate::cli::retired::MOVE_GUIDE),
        "{message}"
    );
    assert!(
        message.contains("restore")
            && message.contains("configuration.md#move-a-lite-bank-to-docker")
    );
    assert!(message.contains("Nothing changed"));
    assert_eq!(
        std::fs::read_to_string(fake.env_file()).unwrap(),
        "# keep this environment\n"
    );
    assert!(bank.join("embedded_pg/PG_VERSION").is_file());
}

#[test]
fn active_lite_bank_gets_migration_advice_before_generic_busy_port() {
    let mut fake = lite_fake();
    initialized_bank(&fake.home.join(".pseudolife-mcp"));
    fake.busy.insert(8765);
    assert!(fake.refused().contains(LITE_REFUSED));
}

#[test]
fn empty_or_cache_only_lite_directory_is_not_a_bank() {
    for contents in ["empty", "cache", "stale-pid", "marker-directory"] {
        let fake = lite_fake();
        let cache = first_lite_dir(&fake).join("embedded_pg/bin");
        std::fs::create_dir_all(&cache).unwrap();
        match contents {
            "cache" => std::fs::write(cache.join("postgres.exe"), b"fixture binary cache").unwrap(),
            "stale-pid" => {
                std::fs::write(cache.parent().unwrap().join("postmaster.pid"), "999999\n").unwrap()
            }
            "marker-directory" => {
                std::fs::create_dir_all(cache.parent().unwrap().join("PG_VERSION")).unwrap()
            }
            _ => {}
        }
        fake.check().unwrap_or_else(|e| panic!("{contents}: {e:?}"));
    }
}

#[test]
fn the_platform_default_and_the_home_location_are_guarded() {
    // test_platform_default_matches_embedded_runtime_and_is_guarded, on the
    // platform the test runs on, with and without the folder variables set.
    for overridden in [true, false] {
        let mut fake = lite_fake();
        if !overridden {
            fake.env.remove("LOCALAPPDATA");
            fake.env.remove("XDG_DATA_HOME");
        }
        let bank = initialized_bank(&first_lite_dir(&fake));
        let message = fake.refused();
        assert!(message.contains(&bank.display().to_string()), "{message}");
    }
}

#[test]
fn custom_data_dir_is_guarded_without_mutating_it() {
    let mut fake = lite_fake();
    let bank = initialized_bank(&fake.root.join("custom bank"));
    fake.env
        .insert("PSEUDOLIFE_MCP_DATA_DIR".into(), bank.display().to_string());
    let message = fake.refused();
    assert!(message.contains(&format!("\"{}\"", bank.display())));
    assert!(bank.join("config.yaml").is_file());
}

#[test]
fn custom_empty_directory_does_not_hide_default_bank() {
    let mut fake = lite_fake();
    let bank = initialized_bank(&first_lite_dir(&fake));
    fake.env.insert(
        "PSEUDOLIFE_MCP_DATA_DIR".into(),
        fake.root.join("empty-custom").display().to_string(),
    );
    assert!(fake.refused().contains(&bank.display().to_string()));
}

#[test]
fn own_configured_docker_reruns_with_stopped_lite_files() {
    for running in [true, false] {
        for host_ip in ["", "127.0.0.1", "0.0.0.0"] {
            let mut fake = lite_fake();
            initialized_bank(&first_lite_dir(&fake));
            fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
            fake.volumes
                .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
            let mut daemon = lite_daemon(running);
            daemon["NetworkSettings"]["Ports"]["8765/tcp"][0]["HostIp"] = json!(host_ip);
            fake.containers.push(daemon);
            if running {
                fake.busy.insert(8765);
            }
            fake.check()
                .unwrap_or_else(|e| panic!("{running} {host_ip}: {e:?}"));
        }
    }
}

#[test]
fn own_stopped_docker_does_not_excuse_active_lite_port() {
    let mut fake = lite_fake();
    initialized_bank(&first_lite_dir(&fake));
    fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
    fake.containers.push(lite_daemon(false));
    fake.busy.insert(8765);
    assert!(fake.refused().contains(LITE_REFUSED));
}

#[test]
fn docker_publication_on_another_address_does_not_excuse_active_lite() {
    for host_ip in ["::1", "192.0.2.2"] {
        let mut fake = lite_fake();
        initialized_bank(&first_lite_dir(&fake));
        fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
        let mut daemon = lite_daemon(true);
        daemon["NetworkSettings"]["Ports"]["8765/tcp"][0]["HostIp"] = json!(host_ip);
        fake.containers.push(daemon);
        fake.busy.insert(8765);
        assert!(fake.refused().contains(LITE_REFUSED));
    }
}

#[test]
fn own_recorded_volumes_allow_rerun_after_compose_down_unless_lite_port_is_busy() {
    for active_lite in [true, false] {
        let mut fake = lite_fake();
        initialized_bank(&first_lite_dir(&fake));
        fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
        fake.volumes
            .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
        if active_lite {
            fake.busy.insert(8765);
            assert!(fake.refused().contains(LITE_REFUSED));
        } else {
            fake.check().unwrap();
        }
    }
}

#[test]
fn partial_docker_setup_is_not_a_completed_migration() {
    for missing in ["env", "daemon"] {
        let mut fake = lite_fake();
        initialized_bank(&first_lite_dir(&fake));
        if missing != "env" {
            fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
        }
        if missing != "daemon" {
            fake.containers.push(lite_daemon(false));
        }
        assert!(fake.refused().contains("lite"), "{missing}");
    }
}

#[test]
fn unrelated_busy_port_without_a_bank_keeps_generic_fix() {
    let mut fake = lite_fake();
    fake.busy.insert(8765);
    assert!(
        fake.refused()
            .contains("Stop or reconfigure the service listening on 8765")
    );
}

#[test]
fn own_udp_publication_does_not_excuse_a_busy_tcp_lite_bank() {
    let mut fake = lite_fake();
    initialized_bank(&first_lite_dir(&fake));
    fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
    let mut daemon = lite_daemon(true);
    daemon["NetworkSettings"]["Ports"] = json!({"8765/udp": [{"HostPort": "8765"}]});
    fake.containers.push(daemon);
    fake.busy.insert(8765);
    assert!(fake.refused().contains(LITE_REFUSED));
    assert!(check_lite(&fake, &fake.containers, true, false, &mut Ports::default()).is_err());
}

#[test]
fn preserved_stopped_cluster_no_longer_blocks_first_docker_setup() {
    let fake = lite_fake();
    let bank = initialized_bank(&first_lite_dir(&fake));
    let preserved = bank.with_file_name(format!(
        "{}.lite-preserved",
        bank.file_name().unwrap().to_string_lossy()
    ));
    std::fs::rename(bank.join("embedded_pg"), &preserved).unwrap();
    fake.check().unwrap();
    assert!(preserved.join("PG_VERSION").is_file());
    assert!(!fake.env_file().exists());
}

#[test]
fn refusal_names_the_steps_that_clear_the_guard_without_deleting_the_bank() {
    let fake = lite_fake();
    initialized_bank(&first_lite_dir(&fake));
    let message = fake.refused();
    assert!(message.contains("--out"));
    assert!(message.to_lowercase().contains("stop"));
    assert!(message.contains("move only embedded_pg"));
}

// -- tests/test_installer_clone_authority.py ---------------------------------

fn authority_daemon(working_dir: Option<&Path>, token: &str, tokens: &str) -> Value {
    let mut d = ours("daemon");
    d["Config"]["Env"] = json!([
        format!("PSEUDOLIFE_MCP_TOKEN={token}"),
        format!("PSEUDOLIFE_MCP_TOKENS={tokens}")
    ]);
    if let Some(dir) = working_dir {
        d["Config"]["Labels"]["com.docker.compose.project.working_dir"] =
            json!(dir.display().to_string());
    }
    d
}

fn saved(fake: &Fake, token: &str, tokens: &str) {
    fake.write_env(&format!(
        "{BEGIN_LINE}\n# extractor: sidecar\n{END_LINE}\nPSEUDOLIFE_MCP_TOKEN={token}\nPSEUDOLIFE_MCP_TOKENS='{tokens}'\n"
    ));
}

#[test]
fn a_second_clone_is_refused_before_credentials_or_config_are_written() {
    let mut fake = Fake::new();
    let original = fake.root.join("original/ops");
    std::fs::create_dir_all(&original).unwrap();
    saved(&fake, "fixture-original-token", "");
    fake.containers.push(authority_daemon(
        Some(&original),
        "fixture-original-token",
        "",
    ));
    assert!(fake.refused().contains("different install directory"));
}

#[test]
fn a_missing_recorded_checkout_names_recovery_without_minting() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-original-token", "");
    let removed = fake.root.join("removed-clone/ops");
    fake.containers.push(authority_daemon(
        Some(&removed),
        "fixture-original-token",
        "",
    ));
    let message = fake.refused();
    assert!(message.contains("recorded install directory") && message.contains("missing"));
}

#[test]
fn a_local_env_cannot_lose_the_existing_bearer_and_mint_another() {
    let mut fake = Fake::new();
    saved(&fake, "", "");
    let ops = fake.root.join("ops");
    fake.containers
        .push(authority_daemon(Some(&ops), "fixture-original-token", ""));
    let message = fake.refused();
    assert!(message.contains("existing daemon authentication"));
    assert!(!message.contains("fixture-original-token"));
}

#[test]
fn unknown_origin_cannot_replace_an_existing_bearer() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-different-token", "");
    fake.containers
        .push(authority_daemon(None, "fixture-original-token", ""));
    assert!(fake.refused().contains("existing daemon authentication"));
}

#[test]
fn explicit_nonempty_auth_change_in_original_env_is_allowed() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-replacement-token", "");
    let ops = fake.root.join("ops");
    fake.containers
        .push(authority_daemon(Some(&ops), "fixture-original-token", ""));
    fake.check().unwrap();
}

#[test]
fn our_original_checkout_with_matching_credentials_is_allowed() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-original-token", "");
    let ops = fake.root.join("ops");
    fake.containers
        .push(authority_daemon(Some(&ops), "fixture-original-token", ""));
    fake.check().unwrap();
}

#[test]
fn valid_multi_principal_entries_are_allowed_on_rerun() {
    let mut fake = Fake::new();
    saved(&fake, "", "fixture-a:client-a,fixture-b:client-b");
    let ops = fake.root.join("ops");
    fake.containers.push(authority_daemon(
        Some(&ops),
        "",
        "fixture-a:client-a,fixture-b:client-b",
    ));
    fake.check().unwrap();
}

#[test]
fn equivalent_multi_principal_order_and_case_do_not_change_auth() {
    let mut fake = Fake::new();
    saved(&fake, "", "fixture-a:CLIENT-A, fixture-b:client-b");
    fake.containers.push(authority_daemon(
        None,
        "",
        "fixture-b:client-b,fixture-a:client-a",
    ));
    fake.check().unwrap();
}

#[test]
fn multiple_env_files_are_named_as_context_not_as_a_missing_file() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-original-token", "");
    let extra = fake.root.join("extra.env");
    std::fs::write(&extra, "EXTRA_SETTING=fixture\n").unwrap();
    let ops = fake.root.join("ops");
    let mut value = authority_daemon(Some(&ops), "fixture-original-token", "");
    value["Config"]["Labels"]["com.docker.compose.project.environment_file"] =
        json!(format!("{},{}", fake.env_file().display(), extra.display()));
    fake.containers.push(value);
    let message = fake.refused();
    assert!(message.contains("multiple environment files"));
    assert!(!message.contains("missing"));
}

#[test]
fn packaged_compose_working_dir_keeps_the_original_env_authority() {
    let mut fake = Fake::new();
    let packaged = fake
        .root
        .join("runtime/site-packages/pseudolife_memory/compose");
    std::fs::create_dir_all(&packaged).unwrap();
    saved(&fake, "fixture-original-token", "");
    let mut value = authority_daemon(Some(&packaged), "fixture-original-token", "");
    value["Config"]["Labels"]["com.docker.compose.project.environment_file"] =
        json!(fake.env_file().display().to_string());
    fake.containers.push(value);
    fake.check().unwrap();
}

#[test]
fn missing_packaged_compose_path_warns_with_matching_original_env() {
    let mut fake = Fake::new();
    saved(&fake, "fixture-original-token", "");
    let pruned = fake.root.join("pruned-runtime/compose");
    let mut value = authority_daemon(Some(&pruned), "fixture-original-token", "");
    value["Config"]["Labels"]["com.docker.compose.project.environment_file"] =
        json!(fake.env_file().display().to_string());
    fake.containers.push(value);
    fake.check().unwrap();
    assert!(
        fake.warnings
            .borrow()
            .iter()
            .any(|w| w.contains("working directory is unavailable"))
    );
}

// -- the native pieces ---------------------------------------------------------

#[test]
fn recorded_values_unquote_and_drop_a_comment_as_python_did() {
    let fake = Fake::new();
    fake.write_env("\u{feff}POSTGRES_PASSWORD='a #b'\nPSEUDOLIFE_BANK_VOLUME=bank # note\nPSEUDOLIFE_STATE_VOLUME=\"\nOTHER=x\n");
    let (values, managed) = environment(&fake, &fake.env_file()).unwrap();
    assert_eq!(values.get("POSTGRES_PASSWORD").unwrap(), "a #b");
    assert_eq!(values.get("PSEUDOLIFE_BANK_VOLUME").unwrap(), "bank");
    assert_eq!(values.get("PSEUDOLIFE_STATE_VOLUME").unwrap(), "");
    assert!(!values.contains_key("OTHER"));
    assert!(!managed);
}

#[test]
fn an_env_file_that_is_not_utf8_refuses() {
    let fake = Fake::new();
    std::fs::write(fake.env_file(), b"POSTGRES_PASSWORD=\xff\n").unwrap();
    assert_eq!(fake.refused(), UNREADABLE);
}

#[test]
fn a_real_listener_makes_the_port_busy() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_eq!(RealHost::default().port_use(port), PortUse::Listener);
    drop(listener);
}

// -- #1905: the port decision, every platform row on every platform -----------

fn probes(plain_bind: Bind, reuse_bind: Option<Bind>, loopback_refused: Option<bool>) -> Probes {
    Probes {
        plain_bind,
        reuse_bind,
        loopback_refused,
    }
}

const PLATFORMS: [Platform; 3] = [Platform::Linux, Platform::OtherUnix, Platform::Windows];
const BINDS: [Option<Bind>; 4] = [
    None,
    Some(Bind::Bound),
    Some(Bind::InUse),
    Some(Bind::Failed),
];
const CONNECTS: [Option<bool>; 3] = [None, Some(false), Some(true)];

#[test]
fn the_port_decision_for_every_platform_row() {
    use Bind::{Bound, Failed, InUse};
    use PortUse::{Free, Listener, Unbindable};
    let (linux, other, windows) = (Platform::Linux, Platform::OtherUnix, Platform::Windows);
    let rows = [
        // A plain bind that succeeds is free everywhere.
        (linux, probes(Bound, None, None), Free),
        (other, probes(Bound, None, None), Free),
        (windows, probes(Bound, None, None), Free),
        // Linux: the SO_REUSEADDR bind passes over TIME-WAIT, and only there.
        (linux, probes(InUse, Some(Bound), None), Free),
        (linux, probes(InUse, Some(InUse), Some(false)), Listener),
        (linux, probes(InUse, Some(InUse), None), Listener),
        (linux, probes(InUse, Some(InUse), Some(true)), Unbindable),
        // Only an address-in-use refusal can be TIME-WAIT.
        (linux, probes(Failed, Some(Failed), Some(true)), Listener),
        // macOS and other Unix: a refused plain bind is never a pass, even
        // were a reuse bind to succeed. A refusal can trigger a wait.
        (other, probes(InUse, None, Some(false)), Listener),
        (other, probes(InUse, None, None), Listener),
        (other, probes(InUse, None, Some(true)), Unbindable),
        (other, probes(InUse, Some(Bound), Some(false)), Listener),
        (other, probes(InUse, Some(Bound), Some(true)), Unbindable),
        (other, probes(Failed, None, Some(true)), Listener),
        // Mirrored WSL can leave the Windows port unavailable too.
        (windows, probes(InUse, None, Some(true)), Unbindable),
        (windows, probes(InUse, None, Some(false)), Listener),
        (windows, probes(InUse, None, None), Listener),
        (windows, probes(Failed, None, None), Listener),
        (windows, probes(InUse, Some(Bound), Some(true)), Unbindable),
    ];
    for (platform, probe, expected) in rows {
        assert_eq!(decide(platform, probe), expected, "{platform:?} {probe:?}");
    }
}

#[test]
fn only_linux_turns_a_refused_plain_bind_into_a_pass() {
    for platform in PLATFORMS {
        for plain in [Bind::InUse, Bind::Failed] {
            for reuse in BINDS {
                for refused in CONNECTS {
                    let probe = probes(plain, reuse, refused);
                    let free = decide(platform, probe) == PortUse::Free;
                    assert_eq!(
                        free,
                        platform == Platform::Linux && reuse == Some(Bind::Bound),
                        "{platform:?} {probe:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn only_an_address_in_use_refused_connect_earns_a_wait() {
    for platform in PLATFORMS {
        for plain in [Bind::InUse, Bind::Failed] {
            for reuse in BINDS {
                for refused in CONNECTS {
                    let probe = probes(plain, reuse, refused);
                    let wait = decide(platform, probe) == PortUse::Unbindable;
                    assert_eq!(
                        wait,
                        plain == Bind::InUse
                            && refused == Some(true)
                            && !(platform == Platform::Linux && reuse == Some(Bind::Bound)),
                        "{platform:?} {probe:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_stopped_publisher_can_release_either_port_during_preflight() {
    for port in [8765, 5433] {
        let mut fake = Fake::new();
        fake.unbindable.insert(port);
        let after = Duration::from_secs(61);
        fake.changes.insert(port, (after, PortUse::Free));
        fake.check().unwrap();
        assert!(fake.elapsed.get() >= after);
        let warnings = fake.warnings.borrow();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(&format!("Waiting for port {port}")));
        assert!(!fake.env_file().exists());
        // The pre-wait view of Docker is too old to authorise the install.
        let calls = fake.calls.borrow();
        assert_eq!(calls.iter().filter(|args| args[0] == "ps").count(), 2);
    }
}

#[test]
fn a_slow_windows_refusal_leaves_time_to_retry_after_time_wait() {
    let mut fake = Fake::new();
    fake.unbindable.insert(8765);
    fake.probe_time = Duration::from_millis(2100);
    fake.changes
        .insert(8765, (Duration::from_secs(64), PortUse::Free));
    fake.check().unwrap();
    assert_eq!(fake.warnings.borrow().len(), 1);
}

#[test]
fn both_ports_share_one_wait_and_the_refusal_names_the_remaining_port() {
    let mut fake = Fake::new();
    fake.unbindable.extend([8765, 5433]);
    fake.changes
        .insert(8765, (Duration::from_secs(60), PortUse::Free));
    let message = fake.refused();
    assert!(message.contains("Port 5433 cannot be bound"), "{message}");
    assert!(!message.contains("another service"), "{message}");
    assert!(message.contains("Rerun in about a minute"), "{message}");
    assert_eq!(fake.elapsed.get(), Duration::from_secs(70));
    assert_eq!(fake.warnings.borrow().len(), 1);
}

#[test]
fn a_listener_on_either_port_ends_the_wait_immediately() {
    for port in [8765, 5433] {
        for delay in [0, 4] {
            let mut fake = Fake::new();
            fake.unbindable.insert(8765);
            let after = Duration::from_secs(delay);
            fake.changes.insert(port, (after, PortUse::Listener));
            let message = fake.refused();
            assert!(message.contains(&format!("service listening on {port}")));
            assert_eq!(fake.elapsed.get(), after);
            assert_eq!(fake.warnings.borrow().len(), usize::from(delay != 0));
        }
    }
}

#[test]
fn a_probe_can_finish_after_the_deadline_but_no_more_start() {
    let mut fake = Fake::new();
    fake.unbindable.extend([8765, 5433]);
    // 7.5 seconds per round. The first probe at 67.5 s ends at 70.25 s.
    fake.probe_time = Duration::from_millis(2750);
    let message = fake.refused();
    assert!(message.contains("Port 8765 cannot be bound"), "{message}");
    assert!(message.contains("Rerun in about a minute"));
    assert_eq!(fake.elapsed.get(), Duration::from_millis(70_250));
}

#[test]
fn a_stack_that_restarts_during_the_wait_can_reclaim_its_port() {
    let mut fake = Fake::new();
    fake.write_env(&format!(
        "{BEGIN_LINE}\n{END_LINE}\nPOSTGRES_PASSWORD=fixture-password\n"
    ));
    fake.containers.push(ours("daemon"));
    fake.stack_after_wait = Some(true);
    fake.unbindable.insert(8765);
    fake.changes
        .insert(8765, (Duration::from_secs(2), PortUse::Listener));
    fake.check().unwrap();
    assert_eq!(fake.elapsed.get(), Duration::from_secs(2));
}

#[test]
fn a_slow_ownership_refresh_keeps_the_last_port_result() {
    for usage in [PortUse::Free, PortUse::Listener] {
        let mut fake = Fake::new();
        fake.unbindable.insert(8765);
        fake.changes.insert(8765, (Duration::from_secs(68), usage));
        fake.refresh_time = Duration::from_secs(2);
        if usage == PortUse::Free {
            fake.check().unwrap();
        } else {
            assert!(fake.refused().contains("service listening on 8765"));
        }
        assert_eq!(fake.elapsed.get(), Duration::from_secs(70));
    }
}

#[test]
fn a_port_no_longer_published_by_our_stack_needs_its_own_check() {
    for (delay, expected) in [
        (0, "service listening on 8765"),
        (2, "Timed out before checking port 8765"),
    ] {
        let mut fake = Fake::new();
        fake.write_env(&format!(
            "{BEGIN_LINE}\n{END_LINE}\nPOSTGRES_PASSWORD=fixture-password\n"
        ));
        fake.containers.push(ours("daemon"));
        fake.stack_after_wait = Some(false);
        fake.busy.insert(8765);
        fake.unbindable.insert(5433);
        fake.changes
            .insert(5433, (Duration::from_secs(68), PortUse::Free));
        fake.refresh_time = Duration::from_secs(delay);
        let message = fake.refused();
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn a_migrated_lite_bank_uses_the_same_probe_when_ownership_is_refreshed() {
    let mut fake = lite_fake();
    initialized_bank(&first_lite_dir(&fake));
    fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
    fake.volumes
        .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
    fake.unbindable.insert(8765);
    fake.changes
        .insert(8765, (Duration::from_secs(68), PortUse::Listener));
    fake.refresh_time = Duration::from_secs(2);
    assert!(fake.refused().contains(LITE_REFUSED));
}

#[test]
fn our_own_publication_is_not_refused_when_unbindable() {
    let mut fake = Fake::new();
    fake.write_env(&format!(
        "{BEGIN_LINE}\n# extractor: sidecar\n{END_LINE}\nPOSTGRES_PASSWORD=fixture-password\n"
    ));
    fake.volumes
        .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
    fake.containers.push(ours("daemon"));
    fake.unbindable.insert(8765);
    fake.check().unwrap();
    assert!(fake.elapsed.get().is_zero());
}

#[test]
fn leftovers_on_the_lite_port_are_not_an_active_lite_bank() {
    // After a completed migration and a compose down, nothing answering on
    // 8765 is not a running lite daemon: the port's own refusal applies.
    let mut fake = lite_fake();
    initialized_bank(&first_lite_dir(&fake));
    fake.write_env(&format!("{BEGIN_LINE}\n{END_LINE}\n"));
    fake.volumes
        .extend(["pseudolife-mcp-bank".into(), "pseudolife-mcp-state".into()]);
    fake.unbindable.insert(8765);
    let message = fake.refused();
    assert!(!message.contains(LITE_REFUSED), "{message}");
    assert!(message.contains("Rerun in about a minute"), "{message}");
}

// -- #1905: a stopped service's closed connections are not a service in use ---
//
// These reproduce native Unix TIME-WAIT. The Windows case needs a
// publisher inside WSL with mirrored networking.

/// 127.0.0.1:`port` as a `sockaddr_in`.
#[cfg(unix)]
fn loopback_address(port: u16) -> libc::sockaddr_in {
    // SAFETY: an all-zero sockaddr_in is a valid value.
    #[allow(unsafe_code)]
    let mut address: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    {
        address.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    address.sin_family = libc::AF_INET as libc::sa_family_t;
    address.sin_port = port.to_be();
    address.sin_addr = libc::in_addr {
        s_addr: u32::from(std::net::Ipv4Addr::LOCALHOST).to_be(),
    };
    address
}

/// The check before #1905: whether a plain socket (no SO_REUSEADDR) cannot
/// bind 127.0.0.1:`port`.
#[cfg(unix)]
fn plain_bind_refused(port: u16) -> bool {
    let address = loopback_address(port);
    // SAFETY: a fresh socket, bound once and closed; the address is a valid
    // sockaddr_in of the size passed.
    #[allow(unsafe_code)]
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(fd >= 0);
        let bound = libc::bind(
            fd,
            std::ptr::addr_of!(address).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        libc::close(fd);
        bound != 0
    }
}

/// A listener on 127.0.0.1 at an ephemeral port: std's, which sets
/// SO_REUSEADDR on Unix as Go's listeners (the container runtime's port
/// publisher among them) do, or with `plain` one without that option.
#[cfg(unix)]
fn loopback_listener(plain: bool) -> std::net::TcpListener {
    if !plain {
        return std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    }
    use std::os::fd::FromRawFd;
    let address = loopback_address(0);
    // SAFETY: a fresh socket bound and listening, then owned by the returned
    // TcpListener, which closes it.
    #[allow(unsafe_code)]
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(fd >= 0);
        let bound = libc::bind(
            fd,
            std::ptr::addr_of!(address).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        assert_eq!(bound, 0);
        assert_eq!(libc::listen(fd, 8), 0);
        std::net::TcpListener::from_raw_fd(fd)
    }
}

/// The TCP states /proc/net/tcp shows for local port `port`, as hex codes
/// ("06" TIME-WAIT, "0A" LISTEN).
#[cfg(target_os = "linux")]
fn tcp_states(port: u16) -> Vec<String> {
    std::fs::read_to_string("/proc/net/tcp")
        .unwrap()
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let local = u16::from_str_radix(fields.get(1)?.rsplit(':').next()?, 16).ok()?;
            (local == port).then(|| fields.get(3).map(|s| (*s).to_owned()))?
        })
        .collect()
}

/// Leaves `listener`'s port holding only closed connections: one connection
/// is accepted and closed by the accepting side first (which keeps its
/// TIME-WAIT), then the client and the listener close. On Linux it returns
/// once /proc/net/tcp shows that port in TIME-WAIT and nothing else.
#[cfg(unix)]
fn time_wait_only(listener: std::net::TcpListener) -> u16 {
    use std::io::Read;
    let port = listener.local_addr().unwrap().port();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    drop(accepted);
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(
        client.read(&mut [0u8; 1]).unwrap(),
        0,
        "the close reached the client"
    );
    drop(client);
    drop(listener);
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let states = tcp_states(port);
            if !states.is_empty() && states.iter().all(|s| s == "06") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "port {port} never held TIME-WAIT alone: {states:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    port
}

/// The state built really made the old check answer "busy" (asserted on
/// Linux, where it was measured); elsewhere false means the platform's bind
/// ignores TIME-WAIT, so the case has nothing to prove.
#[cfg(unix)]
fn old_check_refused(port: u16) -> bool {
    let refused = plain_bind_refused(port);
    #[cfg(target_os = "linux")]
    assert!(
        refused,
        "the old check passes port {port}: the test proves nothing"
    );
    refused
}

#[cfg(unix)]
#[test]
fn time_wait_left_by_a_stopped_service_is_not_a_service_in_use() {
    // The issue's repro: the uninstalled daemon's publisher (SO_REUSEADDR,
    // as std's listener here) left closed connections and no listener.
    let port = time_wait_only(loopback_listener(false));
    if !old_check_refused(port) {
        return;
    }
    let mut fake = Fake::new();
    fake.real.insert(8765, port);
    match fake.check() {
        Ok(()) => {}
        Err(Refusal(message)) => {
            assert!(!message.contains("in use by another service"), "{message}");
            // Only macOS may still refuse, and only with the rerun wording.
            #[cfg(target_os = "linux")]
            panic!("refused: {message}");
        }
    }
}

#[cfg(unix)]
#[test]
fn time_wait_no_bind_can_reuse_names_the_rerun_not_a_service() {
    // A server without SO_REUSEADDR leaves leftovers that no publisher can
    // bind over either (measured on Linux): a refusal, with the true cause.
    let port = time_wait_only(loopback_listener(true));
    if !old_check_refused(port) {
        return;
    }
    let mut fake = Fake::new();
    fake.real.insert(8765, port);
    let message = fake.refused();
    assert!(!message.contains("in use by another service"), "{message}");
    assert!(message.contains("Rerun in about a minute"), "{message}");
}

#[cfg(unix)]
#[test]
fn a_listener_beside_time_wait_leftovers_is_still_a_service_in_use() {
    for address in [
        std::net::Ipv4Addr::LOCALHOST,
        std::net::Ipv4Addr::UNSPECIFIED,
    ] {
        let port = time_wait_only(loopback_listener(false));
        let listener = std::net::TcpListener::bind((address, port)).unwrap();
        #[cfg(target_os = "linux")]
        {
            let states = tcp_states(port);
            assert!(
                states.iter().any(|s| s == "06") && states.iter().any(|s| s == "0A"),
                "{address}: {states:?}"
            );
        }
        let mut fake = Fake::new();
        fake.real.insert(8765, port);
        let message = fake.refused();
        assert!(
            message.starts_with("Port 8765 is already in use by another service. Stop or reconfigure the service listening on 8765"),
            "{address}: {message}"
        );
        drop(listener);
    }
}

#[cfg(unix)]
#[test]
fn a_listener_without_so_reuseaddr_makes_the_port_busy() {
    // The reuse bind is tried on Linux: it must still fail beside a listener
    // that never set the option.
    let listener = loopback_listener(true);
    let port = listener.local_addr().unwrap().port();
    assert_eq!(RealHost::default().port_use(port), PortUse::Listener);
    drop(listener);
}

#[cfg(unix)]
#[test]
fn a_listener_on_every_address_makes_the_loopback_port_busy() {
    // std's listener sets SO_REUSEADDR: the shape a loopback bind with that
    // option would pass on macOS.
    let listener = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_eq!(RealHost::default().port_use(port), PortUse::Listener);
    drop(listener);
}

#[test]
fn a_paused_postgres_is_named_first_with_its_fix() {
    // An installer run stopped while it kept a copy of the container can
    // leave PostgreSQL paused (issue #2363): the next run says so before
    // any probe, which would otherwise blame the password.
    let mut fake = Fake::new();
    let mut c = ours("postgres");
    c["State"]["Paused"] = json!(true);
    fake.containers.push(c);
    let message = fake.refused();
    assert!(message.contains("is paused"), "{message}");
    assert!(
        message.contains("docker unpause pseudolife-mcp-postgres"),
        "{message}"
    );
    assert!(!fake.calls.borrow().iter().any(|c| c[0] == "exec"));
    // Unpaused, the same host passes.
    let mut fake = Fake::new();
    fake.write_env("POSTGRES_PASSWORD=fixture-password\n");
    let mut c = ours("postgres");
    c["State"]["Paused"] = json!(false);
    fake.containers.push(c);
    fake.check().unwrap();
}

#[test]
fn a_stopped_local_postgres_left_behind_does_not_block_a_rerun() {
    // A stack moved to an external database can keep its old, stopped local
    // PostgreSQL container, whose image may be gone: preflight does not
    // refuse it (stage 7 decides, from the stack's own services, issue
    // #2363). Any Docker call about its image would fail this fixture.
    let mut fake = Fake::new();
    fake.write_env("POSTGRES_PASSWORD=fixture-password\n");
    let mut c = ours("postgres");
    c["State"]["Running"] = json!(false);
    c["Image"] = json!("sha256:gone");
    fake.containers.push(c);
    fake.check().unwrap();
    assert!(
        !fake
            .calls
            .borrow()
            .iter()
            .any(|c| c[0] == "image" || c[0] == "images")
    );
}
