//! Every cut of a container replacement, settled by the next run against a
//! scripted Docker engine (issue #2740).
use super::*;
use std::sync::{Arc, Mutex};

const OLD: &str = "0123456789abcdef";
const NEW: &str = "fedcba9876543210";
const OLD_PG: &str = "aaaabbbbccccdddd";
const NEW_PG: &str = "ddddccccbbbbaaaa";
const ACTIVATION: &str = "11112222333344445555666677778888";
const HASH: &str = "2222222222222222bbbb";
const PGDATA: &str = "/var/lib/postgresql/18/docker";
const CLUSTER: &str = "7300000000000000001";

/// A Docker engine with containers by name. It refuses what Docker refuses
/// (two containers of one name, removing a running one), knows no `compose`,
/// and panics on whatever could touch a volume or start two servers on one.
struct Engine {
    containers: Vec<(String, Value)>,
    calls: Vec<String>,
    /// How many more commands that change something are answered; after them
    /// the run is as good as killed.
    left: Option<usize>,
    /// How many more looks find a container that the engine is removing.
    fading: usize,
    id: &'static str,
    /// What the server answers inside its container; `Null` is no answer.
    health: Value,
    /// How many authenticated reads it still refuses.
    refused: usize,
    /// The image is the retired Python server's: no curl in it.
    python: bool,
}

fn container(id: &str, service: &str, status: &str, label: (&str, &str)) -> Value {
    json!({
        "Id": id,
        "State": {"Status": status},
        "Config": {
            "Labels": {
                "com.docker.compose.project": "pseudolife-mcp",
                "com.docker.compose.service": service,
                (label.0): label.1,
            },
            "Env": ["PSEUDOLIFE_MCP_TOKEN=bearer-of-the-test", format!("PGDATA={PGDATA}")],
        },
    })
}
fn daemon(id: &str, status: &str) -> Value {
    let activation = if id == NEW { ACTIVATION } else { "previous" };
    container(
        id,
        DAEMON_SERVICE,
        status,
        (engine::ACTIVATION_LABEL, activation),
    )
}
fn server(id: &str, status: &str) -> Value {
    let hash = if id == NEW_PG { HASH } else { "older" };
    container(
        id,
        postgres::PG_SERVICE,
        status,
        ("com.docker.compose.config-hash", hash),
    )
}

impl Engine {
    fn find(&self, name: &str) -> Option<usize> {
        self.containers
            .iter()
            .position(|(n, c)| n == name || c["Id"] == name)
    }
    fn running(&self, service: &str) -> Vec<&str> {
        self.containers
            .iter()
            .filter(|(_, c)| {
                c["State"]["Status"] == "running"
                    && c["Config"]["Labels"]["com.docker.compose.service"] == service
            })
            .map(|(n, _)| n.as_str())
            .collect()
    }
    /// The server's answer to curl in the container `id`, which reads
    /// `request` as its configuration.
    fn ask(&mut self, id: &str, request: &str) -> (i32, String) {
        let i = self.find(id).expect("a container to ask");
        let c = &self.containers[i].1;
        assert_eq!(c["Id"], id, "a name may be another server's by now");
        if status(c) != "running" || self.health.is_null() {
            return (7, String::new());
        }
        assert!(request.contains("noproxy = \"*\"\n"), "{request}");
        let given = |key: &str| {
            request
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{key} = ")))
                .map(|value| serde_json::from_str::<String>(value).unwrap())
        };
        let url = given("url").unwrap();
        let (code, body) = match url.strip_prefix("http://127.0.0.1:8765").unwrap() {
            "/health" => {
                assert_eq!(given("header"), None, "/health needs no bearer");
                (200, self.health.to_string())
            }
            "/api/facts?limit=1" if self.refused > 0 => {
                self.refused -= 1;
                (503, "{}".into())
            }
            "/api/facts?limit=1" => {
                let own = c["Config"]["Env"][0].as_str().unwrap();
                let bearer = own.strip_prefix("PSEUDOLIFE_MCP_TOKEN=").unwrap();
                let bearer = format!("Authorization: Bearer {bearer}");
                if given("header") == Some(bearer) {
                    (200, json!({"entries": []}).to_string())
                } else {
                    (401, "{}".into())
                }
            }
            _ => panic!("asked {url}"),
        };
        (0, format!("{body}\n{code}"))
    }
    /// The same question through the image's Python.
    fn ask_python(&mut self, id: &str, request: &str) -> (i32, String) {
        let request: Value = serde_json::from_str(request).unwrap();
        let mut curl = format!(
            "noproxy = \"*\"\nurl = {}\n",
            json!(format!(
                "http://127.0.0.1:8765{}",
                request["path"].as_str().unwrap()
            ))
        );
        let headers = request["headers"].as_object().unwrap();
        if let Some(bearer) = headers.get("Authorization") {
            let header = format!("Authorization: {}", bearer.as_str().unwrap());
            curl += &format!("header = {}\n", json!(header));
        }
        assert_eq!(headers.len(), curl.lines().count() - 2, "{request}");
        self.ask(id, &curl)
    }
    fn answer(&mut self, args: &[String]) -> (i32, String) {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        if a[0] == "info" {
            return (0, format!("{}\n", self.id));
        }
        let none = || (1, "Error response from daemon: No such container".into());
        match a.as_slice() {
            ["inspect", name] => {
                if let Some(i) = self.find(name)
                    && matches!(status(&self.containers[i].1), "removing" | "dead")
                {
                    if self.fading == 0 {
                        self.containers.remove(i);
                    } else {
                        self.fading -= 1;
                    }
                }
                return self
                    .find(name)
                    .map_or_else(none, |i| (0, json!([self.containers[i].1]).to_string()));
            }
            ["inspect", "-f", format, name] => {
                let Some(i) = self.find(name) else {
                    return none();
                };
                let c = &self.containers[i].1;
                let id = c["Id"].as_str().unwrap();
                return match *format {
                    "{{.Id}}" => (0, id.to_owned()),
                    "{{json .Config.Env}}" => (0, c["Config"]["Env"].to_string()),
                    _ => postgres::state_answer(format, id, status(c), "healthy"),
                };
            }
            ["exec", PG_CONTAINER, "sh", ..] => return (0, CLUSTER.into()),
            ["exec", "-i", _, "curl", ..] if self.python => {
                return (
                    127,
                    r#"exec: "curl": executable file not found in $PATH"#.into(),
                );
            }
            ["exec", "-i", id, "curl", "-q", "-K", "-", request] => return self.ask(id, request),
            ["exec", "-i", _, "python3", ..] if !self.python => {
                return (
                    127,
                    r#"exec: "python3": executable file not found in $PATH"#.into(),
                );
            }
            [
                "exec",
                "-i",
                id,
                "python3",
                "-I",
                "-c",
                PYTHON_ASKS,
                request,
            ] => {
                return self.ask_python(id, request);
            }
            _ => {}
        }
        if let Some(left) = &mut self.left {
            if *left == 0 {
                return (1, "the run was cut here".into());
            }
            *left -= 1;
        }
        self.calls.push(a.join(" "));
        let status = |engine: &mut Self, name: &str, to: &str| match engine.find(name) {
            Some(i) => {
                engine.containers[i].1["State"]["Status"] = json!(to);
                (0, String::new())
            }
            None => none(),
        };
        let answered = match a.as_slice() {
            ["stop", "-t", _, name] => status(self, name, "exited"),
            ["start", name] | ["restart", "-t", _, name] => status(self, name, "running"),
            ["rename", from, to] => {
                assert!(self.find(to).is_none(), "the name {to} is taken");
                let i = self.find(from).expect("a container to rename");
                self.containers[i].0 = (*to).to_owned();
                (0, String::new())
            }
            ["rm", name] => {
                let i = self.find(name).expect("a container to remove");
                assert_ne!(self.containers[i].1["State"]["Status"], "running");
                self.containers.remove(i);
                (0, String::new())
            }
            // `compose`, `rm -v`, `rm -f`, `volume ...`.
            _ => panic!("the repair may not run docker {a:?}"),
        };
        for service in [DAEMON_SERVICE, postgres::PG_SERVICE] {
            assert!(
                self.running(service).len() <= 1,
                "two servers at once: {:?}",
                self.calls
            );
        }
        answered
    }
}

struct Host {
    engine: Arc<Mutex<Engine>>,
    data: PathBuf,
    /// Dropped last: what this test's update started is gone by then.
    _turn: Option<Turn>,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.data);
    }
}

fn temporary(old: &str, name: &str) -> String {
    format!("{}_{name}", &old[..12])
}

/// A test that starts children which stay runs alone here: a child started
/// while another test's update shares its lock inherits that one too. The
/// others run side by side; the count is theirs, -1 the one that is alone.
static TURNS: (Mutex<i32>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());
struct Turn(i32);
impl Turn {
    fn take(alone: bool) -> Self {
        let mut count = TURNS.0.lock().unwrap();
        while if alone { *count != 0 } else { *count < 0 } {
            count = TURNS.1.wait(count).unwrap();
        }
        let step = if alone { -1 } else { 1 };
        *count += step;
        Self(step)
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        *TURNS.0.lock().unwrap() -= self.0;
        TURNS.1.notify_all();
    }
}

impl Host {
    fn new(containers: Vec<(String, Value)>) -> Self {
        let turn = Turn::take(false);
        let mut host = Self::beside(containers);
        host._turn = Some(turn);
        host
    }
    /// For a test that holds its own [`Turn`].
    fn beside(containers: Vec<(String, Value)>) -> Self {
        let data = seams::temp_root().join(format!("pl-cut-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(data.join("update-engine")).unwrap();
        Self {
            engine: Arc::new(Mutex::new(Engine {
                containers,
                calls: vec![],
                left: None,
                fading: 0,
                id: "ENGINE:A",
                health: healthy(),
                refused: 0,
                python: false,
            })),
            data,
            _turn: None,
        }
    }
    fn update(&self) -> Update {
        let mut update = Update::new(Options::parse(vec![]).unwrap());
        update.o.as_json = true;
        update.o.health_retries = 1;
        update.o.health_delay_ms = 0;
        // Never the machine's own Docker, nor a lookup of it.
        update.docker = "scripted-docker".into();
        update.data_override = Some(self.data.clone());
        update.health_probe = Some(|| panic!("the configured address was asked"));
        let engine = self.engine.clone();
        update.command_script = Some(Box::new(move |args| engine.lock().unwrap().answer(args)));
        update
    }
    /// The server answers `health`, after it refused `refused` reads.
    fn answers(&self, health: Value, refused: usize) {
        let mut engine = self.engine.lock().unwrap();
        engine.health = health;
        engine.refused = refused;
    }
    /// What an update leaves that is cut off while it replaces a container:
    /// its record and its note.
    fn note(&self, phase: Phase, postgres: bool) {
        let mut update = self.update();
        update.lock = Some(update.own_lock().unwrap());
        update.record_begin();
        update.record_back(record::Back {
            from: Some("9.9.8".into()),
            to: "9.9.9".into(),
            commands: vec!["      docker compose THE-WAY-BACK".into()],
            complete: false,
            backup: json!({}),
            bank: None,
            schema_before: Some(59),
            schema: Some(60),
        });
        update.record_replacing(
            (phase == Phase::Postgres).then_some("docker compose THE-WAY-BACK-FOR-POSTGRESQL"),
        );
        drop(update);
        self.note_alone(phase, postgres);
    }
    /// The same of an updater that kept no record.
    fn note_alone(&self, phase: Phase, postgres: bool) {
        let mut update = self.update();
        update.interrupted = Some(note());
        if postgres {
            update.interrupted.as_mut().unwrap().postgres = Some(PostgresSwap {
                old: OLD_PG.into(),
                new_hash: Some(HASH.into()),
                pgdata: PGDATA.into(),
                identity: CLUSTER.into(),
                restore: "docker compose THE-WAY-BACK-FOR-POSTGRESQL".into(),
            });
        }
        assert!(update.interrupted_save(phase).unwrap());
    }
    fn notes(&self) -> Vec<PathBuf> {
        files(&self.data.join("update-engine"), PREFIX)
    }
    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .engine
            .lock()
            .unwrap()
            .containers
            .iter()
            .map(|(name, c)| format!("{name} {}", status(c)))
            .collect();
        names.sort();
        names
    }
    fn calls(&self) -> Vec<String> {
        self.engine.lock().unwrap().calls.clone()
    }
    /// The repair's record: how it ended, what became of the server, and the
    /// release that its way back leads back from.
    fn record(&self) -> (String, String, Option<String>) {
        let folder = self.data.join("update-engine");
        let found = files(&folder, "update-run-");
        let value: Value = serde_json::from_slice(&fs::read(&found[0]).unwrap()).unwrap();
        assert!(value["run"]["ended_at"].is_i64(), "{value}");
        let to = value["way_back"]["to"].as_str().map(str::to_owned);
        // A way back that no longer applies leaves no file either.
        assert_eq!(files(&folder, "way-back-").len(), usize::from(to.is_some()));
        let text = |key: &str| value["run"][key].as_str().unwrap().to_owned();
        (text("outcome"), text("server"), to)
    }
}

fn note() -> Note {
    Note {
        format: FORMAT,
        phase: Phase::Daemon,
        updater: 0,
        target: "9.9.9".into(),
        previous: Some("9.9.8".into()),
        project: "pseudolife-mcp".into(),
        old_daemon: OLD.into(),
        service: Some(json!({"image": "image:9.9.9", "labels": {
            (engine::ENGINE_LABEL): "rust",
            (engine::ACTIVATION_LABEL): ACTIVATION,
            (engine::RELEASE_LABEL): "9.9.9",
        }})),
        schema: Some(60),
        schema_before: Some(59),
        postgres: None,
        daemon_only: false,
        go_back: vec!["      docker compose THE-WAY-BACK".into()],
    }
}

fn healthy() -> Value {
    json!({
        "status": "ok", "ready": true, "auth": true, "version": "9.9.9", "schema": 60,
        "persist_errors": 0, "counters_import_required": false,
    })
}

/// A cut's name, the containers it leaves, and whether the new one is what
/// remains.
type Cut = (&'static str, Vec<(String, Value)>, bool);

/// What a replacement leaves when it is cut after each of Compose's steps.
fn cuts(name: &str, old: Value, new: Value) -> Vec<Cut> {
    let short = temporary(old["Id"].as_str().unwrap(), name);
    let with = |c: &Value, status: &str| {
        let mut c = c.clone();
        c["State"]["Status"] = json!(status);
        c
    };
    let name = || name.to_owned();
    vec![
        (
            "before anything",
            vec![(name(), with(&old, "running"))],
            false,
        ),
        (
            "created",
            vec![
                (name(), with(&old, "running")),
                (short.clone(), with(&new, "created")),
            ],
            false,
        ),
        (
            "old stopped",
            vec![
                (name(), with(&old, "exited")),
                (short.clone(), with(&new, "created")),
            ],
            false,
        ),
        ("old removed", vec![(short, with(&new, "created"))], true),
        ("renamed", vec![(name(), with(&new, "created"))], true),
        ("started", vec![(name(), with(&new, "running"))], true),
        ("stopped since", vec![(name(), with(&new, "exited"))], true),
    ]
}

#[test]
fn every_cut_of_the_daemon_replacement_ends_with_one_running_server() {
    for (cut, containers, new) in cuts(DAEMON_CONTAINER, daemon(OLD, ""), daemon(NEW, "")) {
        let host = Host::new(containers);
        host.note(Phase::Daemon, false);
        let mut update = host.update();
        update
            .settle_interrupted()
            .unwrap_or_else(|e| panic!("{cut}: {e}"));
        assert_eq!(
            host.names(),
            [format!("{DAEMON_CONTAINER} running")],
            "{cut}"
        );
        let steps = update.report.steps.join("\n");
        let accepted = host
            .data
            .join("update-engine/docker-compose.release-accepted.json");
        if new {
            assert!(
                steps.contains("finished the server step of the unfinished update to 9.9.9"),
                "{cut}: {steps}"
            );
            assert_eq!(
                engine::selection(&accepted).unwrap().unwrap()["labels"][engine::ACTIVATION_LABEL],
                ACTIVATION,
                "{cut}"
            );
            // The apps are still to do, and this run knows.
            assert!(update.interrupted_clients("9.9.9"), "{cut}");
            assert!(!update.interrupted_clients("9.9.10"), "{cut}");
            assert_eq!(host.notes().len(), 1, "{cut}");
            let ended = ("unfinished".into(), "accepted".into(), Some("9.9.9".into()));
            assert_eq!(host.record(), ended, "{cut}");
        } else {
            assert!(
                steps.contains("release 9.9.8 runs again. The update starts over"),
                "{cut}: {steps}"
            );
            assert!(!accepted.exists(), "{cut}");
            assert!(host.notes().is_empty(), "{cut}");
            let ended = ("undone".into(), "restored".into(), None);
            assert_eq!(host.record(), ended, "{cut}");
        }
        // The next run after a settled one finds nothing more to do.
        let before = host.calls().len();
        host.update().settle_interrupted().unwrap();
        assert_eq!(host.calls().len(), before, "{cut}");
    }
}

#[test]
fn every_cut_of_the_postgresql_replacement_ends_with_one_running_server() {
    for (cut, mut containers, _) in cuts(PG_CONTAINER, server(OLD_PG, ""), server(NEW_PG, "")) {
        containers.push((DAEMON_CONTAINER.into(), daemon(OLD, "running")));
        let host = Host::new(containers);
        host.note(Phase::Postgres, true);
        let mut update = host.update();
        update
            .settle_interrupted()
            .unwrap_or_else(|e| panic!("{cut}: {e}"));
        assert_eq!(
            host.names(),
            [
                format!("{DAEMON_CONTAINER} running"),
                format!("{PG_CONTAINER} running")
            ],
            "{cut}"
        );
        assert!(host.notes().is_empty(), "{cut}");
        // The daemon never moved: no way back from a release, but
        // PostgreSQL's own line stays.
        let (outcome, server, to) = host.record();
        assert_eq!((outcome.as_str(), server.as_str()), ("undone", "restored"));
        assert_eq!(to.as_deref(), Some("9.9.8"), "{cut}");
    }
}

#[test]
fn a_second_cut_at_any_step_of_the_repair_is_settled_the_same_way() {
    for (cut, containers, _) in cuts(DAEMON_CONTAINER, daemon(OLD, ""), daemon(NEW, "")) {
        for left in 0..5 {
            let host = Host::new(containers.clone());
            host.note(Phase::Daemon, false);
            host.engine.lock().unwrap().left = Some(left);
            let first = host.update().settle_interrupted();
            if first.is_err() {
                assert_eq!(host.notes().len(), 1, "{cut}, cut again after {left}");
            }
            host.engine.lock().unwrap().left = None;
            host.update()
                .settle_interrupted()
                .unwrap_or_else(|e| panic!("{cut}, cut again after {left}: {e}"));
            assert_eq!(
                host.names(),
                [format!("{DAEMON_CONTAINER} running")],
                "{cut}, cut again after {left}"
            );
        }
    }
}

#[test]
fn a_stop_the_engine_may_still_carry_out_is_finished_before_the_start() {
    // "running" while the engine goes on stopping it for a client that is
    // gone: only a stop that returned makes the start last.
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
        (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
    ]);
    host.note(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert_eq!(
        host.calls(),
        [
            format!("stop -t {DAEMON_STOP_TIMEOUT} {OLD}"),
            format!("start {OLD}"),
            format!("rm {NEW}"),
        ]
    );
}

#[test]
fn a_new_server_that_stays_unhealthy_is_refused_with_the_whole_way_back() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(NEW, "running"))]);
    host.note(Phase::Daemon, false);
    let health = json!({"status": "ok", "ready": true, "version": "9.9.8", "schema": 60});
    host.answers(health, 0);
    for _ in 0..2 {
        let error = host.update().settle_interrupted().unwrap_err();
        assert_eq!(error.exit_code, 1);
        assert!(
            error.message.contains(
                "the update to 9.9.9 did not finish, and the new server fails its health check: version \"9.9.8\" instead of \"9.9.9\""
            ),
            "{error}"
        );
        assert!(
            error.message.contains(
                "To go back to release 9.9.8 instead:\n      docker compose THE-WAY-BACK"
            ),
            "{error}"
        );
        assert!(!error.message.contains("bearer-of-the-test"), "{error}");
        // Nothing was replaced, and the next run looks again.
        assert_eq!(host.names(), [format!("{DAEMON_CONTAINER} running")]);
        assert_eq!(host.notes().len(), 1);
        assert!(host.calls().is_empty());
        // The new server is in place, so the way back from it is kept.
        let ended = ("failed".into(), "replacing".into(), Some("9.9.9".into()));
        assert_eq!(host.record(), ended);
    }
}

#[test]
fn a_removal_the_engine_is_still_at_is_waited_for() {
    for state in ["removing", "dead"] {
        let host = Host::new(vec![
            (DAEMON_CONTAINER.into(), daemon(OLD, state)),
            (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
        ]);
        host.note(Phase::Daemon, false);
        host.engine.lock().unwrap().fading = 2;
        host.update().settle_interrupted().unwrap();
        assert_eq!(
            host.calls(),
            [
                format!("rename {NEW} {DAEMON_CONTAINER}"),
                format!("start {NEW}")
            ],
            "{state}"
        );
    }
}

#[test]
fn a_removal_a_power_cut_stopped_for_good_is_finished() {
    // Docker calls it `dead`, never starts it again, and keeps its name.
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "dead")),
        (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
    ]);
    host.note(Phase::Daemon, false);
    host.engine.lock().unwrap().fading = usize::MAX;
    host.update().settle_interrupted().unwrap();
    assert_eq!(
        host.calls(),
        [
            format!("rm {OLD}"),
            format!("rename {NEW} {DAEMON_CONTAINER}"),
            format!("start {NEW}")
        ]
    );
    // Without a replacement to take its place it is left where it is.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "dead"))]);
    host.note(Phase::Daemon, false);
    host.engine.lock().unwrap().fading = usize::MAX;
    let _ = host.update().settle_interrupted();
    assert!(!host.calls().iter().any(|c| c.starts_with("rm")));
}

#[test]
fn a_scheduled_run_never_stops_a_server() {
    let pair = |name: &str, old: Value, new: Value| {
        let short = temporary(old["Id"].as_str().unwrap(), name);
        vec![(name.to_owned(), old), (short, new)]
    };
    let previous = (DAEMON_CONTAINER.to_owned(), daemon(OLD, "running"));
    let mut cuts = vec![];
    for (old, new) in [
        ("running", "created"),
        ("restarting", "created"),
        ("paused", "created"),
        ("exited", "running"),
    ] {
        cuts.push((
            pair(DAEMON_CONTAINER, daemon(OLD, old), daemon(NEW, new)),
            Phase::Daemon,
        ));
        let mut postgres = pair(PG_CONTAINER, server(OLD_PG, old), server(NEW_PG, new));
        postgres.push(previous.clone());
        cuts.push((postgres, Phase::Postgres));
    }
    for (containers, phase) in cuts {
        let host = Host::new(containers);
        host.note(phase, phase == Phase::Postgres);
        let before = host.names();
        let mut update = host.update();
        update.o.unattended = true;
        // What the run that was cut off wrote down stays too.
        let folder = host.data.join("update-engine");
        let record = files(&folder, "update-run-").remove(0);
        let written = fs::read(&record).unwrap();
        let error = update.settle_interrupted().unwrap_err();
        assert_eq!(error.exit_code, unattended::HELD_OFF, "{before:?}: {error}");
        assert_eq!(fs::read(&record).unwrap(), written);
        assert!(
            error.message.contains("run pseudolife-mcp update yourself"),
            "{error}"
        );
        // Nothing was changed, also not before it noticed.
        assert!(host.calls().is_empty(), "{:?}", host.calls());
        assert_eq!(host.names(), before);
        assert_eq!(host.notes().len(), 1);
        // The user's own run does it.
        host.update().settle_interrupted().unwrap();
        assert!(host.notes().is_empty());
    }
    // One that runs and does not answer is not restarted either.
    let host = Host::new(vec![previous]);
    host.note(Phase::Daemon, false);
    host.answers(Value::Null, 0);
    let mut update = host.update();
    update.o.unattended = true;
    assert!(update.settle_interrupted().is_err());
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn a_scheduled_run_starts_what_a_cut_left_down() {
    for (cut, containers, new) in cuts(DAEMON_CONTAINER, daemon(OLD, ""), daemon(NEW, "")) {
        let down = !containers.iter().any(|(_, c)| status(c) == "running");
        // The new server that runs already is only checked.
        if !down && !new {
            continue;
        }
        let host = Host::new(containers);
        host.note(Phase::Daemon, false);
        let mut update = host.update();
        update.o.unattended = true;
        update
            .settle_interrupted()
            .unwrap_or_else(|e| panic!("{cut}: {e}"));
        assert_eq!(
            host.names(),
            [format!("{DAEMON_CONTAINER} running")],
            "{cut}"
        );
        let calls = host.calls();
        assert!(
            !calls.iter().any(|c| c.contains("stop")),
            "{cut}: {calls:?}"
        );
        assert_eq!(update.interrupted_clients("9.9.9"), new, "{cut}");
    }
}

#[test]
fn a_server_that_cannot_run_on_the_new_postgresql_is_refused_with_the_way_back_to_the_old_one() {
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
        (PG_CONTAINER.into(), server(NEW_PG, "running")),
    ]);
    host.note(Phase::Postgres, true);
    host.answers(Value::Null, 0);
    let error = host.update().settle_interrupted().unwrap_err();
    assert!(
        error.message.contains(
            "To go back to the previous PostgreSQL container instead:\n      docker compose THE-WAY-BACK-FOR-POSTGRESQL"
        ),
        "{error}"
    );
    // The daemon was never moved, so its way back is not this one's.
    assert!(!error.message.ends_with("THE-WAY-BACK"), "{error}");
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn the_server_is_asked_in_its_container_whatever_its_address_is() {
    // `Host::update` panics when anything is asked outside the container. A
    // bearer may hold what curl's configuration quotes.
    for id in [OLD, NEW] {
        let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(id, "running"))]);
        host.note(Phase::Daemon, false);
        let bearer = r#"PSEUDOLIFE_MCP_TOKEN=a "quoted\" one"#;
        host.engine.lock().unwrap().containers[0].1["Config"]["Env"][0] = json!(bearer);
        let mut update = host.update();
        update.o.daemon_url = "https://bank.example.com".into();
        update.o.origin = options::Origin::Saved;
        update.settle_interrupted().unwrap();
        assert_eq!(update.o.daemon_url, "https://bank.example.com");
    }
    // One that says `ok` and cannot read its bank yet keeps the note.
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
        (PG_CONTAINER.into(), server(NEW_PG, "running")),
    ]);
    host.note(Phase::Postgres, true);
    host.answers(json!({"status": "ok", "ready": false}), usize::MAX);
    assert!(host.update().settle_interrupted().is_err());
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn apps_updated_by_hand_end_the_interrupted_update() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(NEW, "running"))]);
    let by_hand = |target: &str, code: u8, phase: Phase| {
        host.note(phase, false);
        let mut update = host.update();
        update.report.exit_code = code;
        update.interrupted_clients_by_hand(target);
        host.notes().is_empty()
    };
    assert!(by_hand("9.9.9", 0, Phase::Clients));
    // A failed step, and a hand-off that ended before its step.
    for code in [clients::handoff::CLIENT_STEP_FAILED, 1, 2] {
        assert!(!by_hand("9.9.9", code, Phase::Clients), "{code}");
    }
    assert!(!by_hand("9.9.8", 0, Phase::Clients));
    assert!(!by_hand("9.9.9", 0, Phase::Daemon));
}

#[test]
fn a_docker_that_does_not_say_which_engine_it_is_keeps_no_note() {
    // Two such engines would share one note, and act on each other's.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "exited"))]);
    host.note(Phase::Daemon, false);
    host.engine.lock().unwrap().id = "";
    let mut update = host.update();
    assert!(!update.settle_interrupted().unwrap());
    assert!(host.calls().is_empty());
    assert!(
        update.report.steps[0].contains("does not say which engine it is"),
        "{:?}",
        update.report.steps
    );
    assert_eq!(host.notes().len(), 1);
    // An update there goes on, and says what it cannot promise.
    let mut update = host.update();
    update.interrupted = Some(note());
    update.interrupted_daemon().unwrap();
    assert!(update.interrupted.is_none());
    assert!(
        update.report.steps[0].contains("the next run cannot finish it"),
        "{:?}",
        update.report.steps
    );
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn the_installer_leaves_a_running_updates_note_and_files_alone() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    let overlay = host.data.join(format!("update-engine/{CANDIDATE}1.json"));
    fs::write(&overlay, "{}").unwrap();
    let running = UpdateLock::acquire_in(&host.data, None).unwrap();
    host.update().interrupted_forget();
    assert_eq!(host.notes().len(), 1);
    assert!(overlay.exists());
    drop(running);
    host.update().interrupted_forget();
    assert!(host.notes().is_empty());
    assert!(!overlay.exists());
}

#[test]
fn a_previous_server_that_is_down_is_started() {
    // A power cut before Compose created anything, or a first repair that
    // was cut after it removed the replacement.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "exited"))]);
    host.note(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert_eq!(host.calls(), [format!("start {OLD}")]);
    assert!(host.notes().is_empty());
}

#[test]
fn a_previous_server_that_stays_unhealthy_is_refused_with_the_whole_way_back() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    host.answers(Value::Null, 0);
    let error = host.update().settle_interrupted().unwrap_err();
    assert!(
        error.message.contains(
            "the previous server runs but fails its health check: /health did not answer"
        ),
        "{error}"
    );
    assert!(
        error.message.contains("docker compose THE-WAY-BACK"),
        "{error}"
    );
    // One restart, then the next run looks again.
    assert_eq!(
        host.calls(),
        [format!("restart -t {DAEMON_STOP_TIMEOUT} {OLD}")]
    );
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn the_previous_server_is_waited_for_until_it_reads_its_bank() {
    // A daemon that just started says `ok` while it still loads its models,
    // and refuses reads: the update that follows would stop on that.
    let ok = json!({"status": "ok", "ready": false, "version": "9.9.8", "schema": 59});
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "exited"))]);
    host.note(Phase::Daemon, false);
    host.answers(ok.clone(), 2);
    let mut update = host.update();
    update.o.health_retries = 3;
    update.settle_interrupted().unwrap();
    assert_eq!(host.calls(), [format!("start {OLD}")]);
    // One that never does is refused, and not restarted: it answers.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    host.answers(ok, usize::MAX);
    assert!(host.update().settle_interrupted().is_err());
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    // Without a bearer only its own word tells; an older one does not say.
    for (health, settled) in [
        (json!({"status": "ok", "ready": false}), false),
        (json!({"status": "ok", "ready": true}), true),
        (json!({"status": "ok"}), true),
    ] {
        let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
        host.note(Phase::Daemon, false);
        host.answers(health.clone(), usize::MAX);
        host.engine.lock().unwrap().containers[0].1["Config"]["Env"] = json!([]);
        let mut update = host.update();
        assert_eq!(update.settle_interrupted().is_ok(), settled, "{health}");
        assert_eq!(host.notes().is_empty(), settled, "{health}");
    }
}

#[test]
fn a_server_whose_image_has_no_curl_is_asked_through_its_python() {
    // The previous server is the retired Python one.
    for phase in [Phase::Postgres, Phase::Daemon] {
        let host = Host::new(vec![
            (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
            (PG_CONTAINER.into(), server(NEW_PG, "running")),
        ]);
        host.note(phase, true);
        host.engine.lock().unwrap().python = true;
        host.answers(json!({"status": "ok", "version": "0.27.0"}), 0);
        host.update().settle_interrupted().unwrap();
        assert!(host.calls().is_empty(), "{:?}", host.calls());
        assert!(host.notes().is_empty());
    }
    // One that does not read its bank is refused there too.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    host.engine.lock().unwrap().python = true;
    host.answers(json!({"status": "ok", "version": "0.27.0"}), usize::MAX);
    assert!(host.update().settle_interrupted().is_err());
    assert_eq!(host.notes().len(), 1);
}

/// The Python that asks, run for real against a server of this test. It
/// only ever runs in a Linux container.
#[cfg(unix)]
#[test]
fn the_python_that_asks_prints_the_answer_as_curl_does() {
    use std::io::{Read as _, Write as _};
    let python = crate::cli::program_lookup::find_program_path("python3").expect("python3");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = vec![];
        let mut chunk = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut chunk).unwrap();
            assert_ne!(read, 0, "the request ended early");
            request.extend_from_slice(&chunk[..read]);
        }
        let body = "{\"entries\": [\"\u{e9}\"]}";
        write!(
            stream,
            "HTTP/1.1 503 Not yet\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        String::from_utf8(request).unwrap()
    });
    let script = PYTHON_ASKS.replace("8765", &port);
    let argv = [
        python.to_str().unwrap().to_owned(),
        "-I".into(),
        "-c".into(),
        script,
    ];
    let question = python_question("/api/facts?limit=1", Some("a \"quoted\\\" one"));
    let (code, answer) = seams::run_cli_input(&argv, &question, 60);
    assert_eq!(
        (code, answer.trim_end()),
        (0, "{\"entries\": [\"\u{e9}\"]}\n503")
    );
    let request = server.join().unwrap();
    assert!(
        request.starts_with("GET /api/facts?limit=1 HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(
        request.contains("Authorization: Bearer a \"quoted\\\" one\r\n"),
        "{request}"
    );
}

#[test]
fn after_a_rollback_by_hand_nothing_is_reported_as_unfinished() {
    const THEIRS: &str = "9999888877776666";
    let theirs = |status: &str| {
        let mut c = daemon(THEIRS, status);
        c["Config"]["Labels"][engine::ACTIVATION_LABEL] = json!("theirs");
        (DAEMON_CONTAINER.to_owned(), c)
    };
    let ours = |id: &str, status: &str| (DAEMON_CONTAINER.to_owned(), daemon(id, status));
    let pg = |id: &str, status: &str| (PG_CONTAINER.to_owned(), server(id, status));
    let half = |c: Value| (temporary(OLD, DAEMON_CONTAINER), c);
    for (what, containers, phase, postgres, waits) in [
        (
            "the way back",
            vec![theirs("running")],
            Phase::Daemon,
            false,
            false,
        ),
        (
            "the way back, the server down again",
            vec![theirs("exited")],
            Phase::Daemon,
            false,
            false,
        ),
        (
            "the way back in the apps' step",
            vec![theirs("running")],
            Phase::Clients,
            false,
            false,
        ),
        (
            "the server alone, on the new PostgreSQL",
            vec![theirs("running"), pg(NEW_PG, "running")],
            Phase::Daemon,
            true,
            false,
        ),
        (
            "both servers",
            vec![theirs("running"), pg(THEIRS, "running")],
            Phase::Daemon,
            true,
            false,
        ),
        (
            "PostgreSQL alone, in its own step",
            vec![ours(OLD, "running"), pg(THEIRS, "running")],
            Phase::Postgres,
            true,
            false,
        ),
        (
            "PostgreSQL is down",
            vec![theirs("running"), pg(NEW_PG, "exited")],
            Phase::Daemon,
            true,
            true,
        ),
        (
            "PostgreSQL is gone",
            vec![theirs("running")],
            Phase::Daemon,
            true,
            true,
        ),
        (
            "PostgreSQL's old container beside its replacement",
            vec![theirs("running"), pg(OLD_PG, "running")],
            Phase::Postgres,
            true,
            true,
        ),
        (
            "PostgreSQL back, the server down",
            vec![ours(OLD, "exited"), pg(THEIRS, "running")],
            Phase::Postgres,
            true,
            true,
        ),
        (
            "PostgreSQL back, the new server unchecked",
            vec![ours(NEW, "running"), pg(THEIRS, "running")],
            Phase::Daemon,
            true,
            true,
        ),
        (
            "the cut before the old server went",
            vec![ours(OLD, "running"), half(daemon(NEW, "created"))],
            Phase::Daemon,
            false,
            true,
        ),
        (
            "the new server unchecked",
            vec![ours(NEW, "running")],
            Phase::Daemon,
            false,
            true,
        ),
        (
            "the apps are left",
            vec![ours(NEW, "running")],
            Phase::Clients,
            false,
            true,
        ),
        ("no server at all", vec![], Phase::Daemon, false, true),
    ] {
        let host = Host::new(containers);
        host.note(phase, postgres);
        let update = host.update();
        assert_eq!(update.unfinished_update().is_some(), waits, "{what}");
        // `--check` goes on to what it says without a note.
        let mut check = host.update();
        check.o.check = true;
        assert_eq!(check.settle_interrupted().unwrap(), waits, "{what}");
        assert_eq!(check.report.steps.is_empty(), !waits, "{what}");
        // A question: nothing is changed, and the next run drops the note.
        assert!(host.calls().is_empty(), "{what}");
        assert_eq!(host.notes().len(), 1, "{what}");
        if !waits {
            host.update().settle_interrupted().unwrap();
            assert!(host.calls().is_empty(), "{what}: {:?}", host.calls());
            assert!(host.notes().is_empty(), "{what}");
        }
    }
    // A Docker that stops answering says nothing about who replaced what.
    let host = Host::new(vec![theirs("running")]);
    host.note(Phase::Daemon, false);
    let mut update = host.update();
    let engine = host.engine.clone();
    update.command_script = Some(Box::new(move |args| match args[0].as_str() {
        "inspect" => (1, "Cannot connect to the Docker daemon".into()),
        _ => engine.lock().unwrap().answer(args),
    }));
    assert!(update.unfinished_update().is_some());
}

#[test]
fn an_update_cut_between_the_repair_and_the_apps_step_keeps_its_note() {
    // Between the two locks of this run another one starts, and is killed.
    let interleaved = |theirs: &dyn Fn(&Host)| {
        let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(NEW, "running"))]);
        host.note(Phase::Clients, false);
        let mut update = host.update();
        update.settle_interrupted().unwrap();
        assert!(update.interrupted_clients("9.9.9"));
        theirs(&host);
        let told = update.interrupted_still_ours("9.9.9");
        if told.is_err() {
            // The step itself asks first, before it looks at any app.
            update.o.daemon_only = true;
            assert!(update.interrupted_clients_step("9.9.9", None).is_err());
        }
        (told, host.notes().len())
    };
    // It replaced the server: that is the next run's to settle.
    for phase in [Phase::Postgres, Phase::Daemon] {
        let (told, notes) = interleaved(&|host| host.note(phase, false));
        let error = told.unwrap_err();
        assert!(
            error.message.contains("run pseudolife-mcp update again"),
            "{error}"
        );
        assert_eq!(notes, 1);
    }
    // A newer release's, an unreadable one: no better known.
    for body in [r#"{"format": 999, "target": "9.9.9"}"#, "{"] {
        let (told, notes) = interleaved(&|host| fs::write(&host.notes()[0], body).unwrap());
        assert!(told.is_err(), "{body}");
        assert_eq!(notes, 1);
    }
    // Untouched, or left at the same step of the same release: go on.
    for theirs in [&(|_: &Host| {}) as &dyn Fn(&Host), &|host| {
        host.note(Phase::Clients, false)
    }] {
        let (told, notes) = interleaved(theirs);
        told.unwrap();
        assert_eq!(notes, 1);
    }
    // It ran to its end, perhaps without the apps: they are still updated.
    let (told, notes) = interleaved(&|host| fs::remove_file(&host.notes()[0]).unwrap());
    told.unwrap();
    assert_eq!(notes, 0);
}

#[test]
fn a_container_somebody_else_put_there_is_left_alone() {
    // A rollback by hand, or the installer: neither the old container nor
    // the interrupted activation, and stopped by its owner.
    let mut theirs = daemon("9999888877776666", "exited");
    theirs["Config"]["Labels"][engine::ACTIVATION_LABEL] = json!("theirs");
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), theirs)]);
    host.note(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    assert!(host.notes().is_empty());
}

#[test]
fn a_users_own_container_with_the_temporary_name_is_never_taken() {
    let name = temporary(OLD, DAEMON_CONTAINER);
    let own = json!({"Id": "own", "State": {"Status": "exited"}, "Config": {"Labels": {}}});
    // Beside the old server: it stays, and the old server is not restarted.
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
        (name.clone(), own.clone()),
    ]);
    host.note(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    // Alone: it does not become the server.
    let host = Host::new(vec![(name.clone(), own)]);
    host.note(Phase::Daemon, false);
    let error = host.update().settle_interrupted().unwrap_err();
    assert!(
        error.message.contains("no container of the server"),
        "{error}"
    );
    assert!(error.message.contains("THE-WAY-BACK"), "{error}");
    assert_eq!(host.names(), [format!("{name} exited")]);
    assert!(host.calls().is_empty());
}

#[test]
fn another_docker_engine_never_reads_this_ones_note() {
    // Another Docker context, or another computer that shares the folder,
    // with a stopped server of its own.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon("other", "exited"))]);
    host.note(Phase::Daemon, false);
    host.engine.lock().unwrap().id = "ENGINE:B";
    let mut update = host.update();
    assert!(!update.settle_interrupted().unwrap());
    assert!(host.calls().is_empty());
    assert!(update.report.steps.is_empty(), "{:?}", update.report.steps);
    assert_eq!(update.unfinished_update(), None);
    // Without a server there, the user hears where the update waits, and
    // the run goes on.
    host.engine.lock().unwrap().containers.clear();
    let mut update = host.update();
    assert!(!update.settle_interrupted().unwrap());
    assert!(update.report.steps[0].contains("waits on another Docker"));
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn a_scheduled_repair_that_goes_ahead_is_written_down() {
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "exited")),
        (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
    ]);
    host.note(Phase::Daemon, false);
    let mut update = host.update();
    update.o.unattended = true;
    update.settle_interrupted().unwrap();
    assert_eq!(host.record(), ("undone".into(), "restored".into(), None));
}

#[test]
fn an_update_without_a_record_leaves_no_way_back_to_offer() {
    let named = |host: &Host, running: Option<&str>| host.update().way_back_line(running);
    // An earlier update that did keep one.
    let earlier = |host: &Host| {
        let mut update = host.update();
        update.lock = Some(update.own_lock().unwrap());
        update.record_begin();
        update.record_back(record::Back {
            from: Some("9.9.7".into()),
            to: "9.9.8".into(),
            commands: vec!["      docker compose BACK-TO-9.9.7".into()],
            complete: false,
            backup: json!({}),
            bank: None,
            schema_before: None,
            schema: None,
        });
        update.record_replacing(None);
        update.record_accepted(&Value::Null);
        update.record_done(0);
    };
    // Finished: the older commands lead back from a release that is gone.
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(NEW, "running"))]);
    earlier(&host);
    assert!(named(&host, Some("9.9.8")).is_some());
    host.note_alone(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert_eq!(named(&host, Some("9.9.9")), None);
    assert_eq!(named(&host, None), None);
    assert!(files(&host.data.join("update-engine"), "way-back-").is_empty());
    // Undone: they hold again.
    let host = Host::new(vec![
        (DAEMON_CONTAINER.into(), daemon(OLD, "exited")),
        (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
    ]);
    earlier(&host);
    host.note_alone(Phase::Daemon, false);
    host.update().settle_interrupted().unwrap();
    assert!(named(&host, Some("9.9.8")).is_some());
}

#[test]
fn the_note_is_the_same_whatever_became_of_the_record() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // The record asks first, and gets `answer`. The update runs on ENGINE:A.
    let run = |answer: (i32, &'static str), in_the_way: &[String]| {
        let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
        let folder = host.data.join("update-engine");
        for name in in_the_way {
            fs::create_dir(folder.join(name)).unwrap();
        }
        let mut update = host.update();
        let (engine, asked) = (host.engine.clone(), AtomicUsize::new(0));
        update.command_script = Some(Box::new(move |args| {
            if args[0] == "info" && asked.fetch_add(1, Ordering::SeqCst) == 0 {
                return (answer.0, answer.1.into());
            }
            engine.lock().unwrap().answer(args)
        }));
        update.lock = Some(update.own_lock().unwrap());
        update.record_begin();
        update.interrupted = Some(note());
        assert!(update.interrupted_save(Phase::Daemon).unwrap());
        update.record_replacing(None);
        let path = host.notes().remove(0);
        let records = files(&folder, "update-run-").into_iter();
        let servers: Vec<_> = records
            .filter_map(|path| fs::read(path).ok())
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
            .map(|record| record["run"]["server"].as_str().unwrap().to_owned())
            .collect();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        (name, fs::read(&path).unwrap(), servers)
    };
    let (name, body, servers) = run((0, "ENGINE:A"), &[]);
    assert_eq!(servers, ["replacing"]);
    let own = name.strip_prefix(PREFIX).unwrap();
    let in_the_way = [format!("update-run-{own}")];
    for (case, answer, in_the_way, servers) in [
        ("no answer", (1, "the daemon is starting"), &[][..], &[][..]),
        // Docker was switched to another engine meanwhile. What runs there
        // is not for this record to say.
        ("another Docker", (0, "ENGINE:B"), &[], &["unchanged"]),
        ("cannot be written", (0, "ENGINE:A"), &in_the_way, &[]),
    ] {
        let found = run(answer, in_the_way);
        assert_eq!(found.0, name, "{case}");
        assert_eq!(found.1, body, "{case}");
        assert_eq!(found.2, servers, "{case}");
    }
}

#[test]
fn check_says_that_an_interrupted_update_waits_and_changes_nothing() {
    let host = Host::new(vec![(
        temporary(OLD, DAEMON_CONTAINER),
        daemon(NEW, "created"),
    )]);
    host.note(Phase::Daemon, false);
    let mut update = host.update();
    update.o.check = true;
    assert!(update.settle_interrupted().unwrap());
    assert_eq!(
        update.report.steps,
        ["an unfinished update to 9.9.9 waits: run pseudolife-mcp update"]
    );
    assert!(host.calls().is_empty());
    assert_eq!(host.update().unfinished_update().as_deref(), Some("9.9.9"));
}

#[test]
fn a_note_that_cannot_be_written_stops_before_anything_is_replaced() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    let folder = host.data.join("update-engine");
    fs::remove_dir_all(&folder).unwrap();
    // A file where the folder belongs fails the write as a full disk does.
    fs::write(&folder, "").unwrap();
    let mut update = host.update();
    update.interrupted = Some(note());
    let error = update.interrupted_daemon().unwrap_err();
    assert!(error.message.contains("free disk space"), "{error}");
    assert!(host.calls().is_empty());
}

#[test]
fn a_note_of_a_newer_format_gives_its_way_back_and_changes_nothing() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "exited"))]);
    host.note(Phase::Daemon, false);
    let path = &host.notes()[0];
    fs::write(
        path,
        json!({"format": FORMAT + 1, "target": "10.0.0", "go_back": ["      NEWER-WAY-BACK"]})
            .to_string(),
    )
    .unwrap();
    let error = host.update().settle_interrupted().unwrap_err();
    assert!(error.message.contains("NEWER-WAY-BACK"), "{error}");
    assert!(error.message.contains("Rerun the installer"), "{error}");
    assert!(host.calls().is_empty());
    assert_eq!(host.notes().len(), 1);
}

#[test]
fn a_note_that_cannot_be_read_is_dropped() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    fs::write(&host.notes()[0], "{\"format\": 1, \"ph").unwrap();
    host.update().settle_interrupted().unwrap();
    assert!(host.notes().is_empty());
    assert!(host.calls().is_empty());
}

#[test]
fn files_a_cut_left_beside_the_note_go_with_it() {
    let host = Host::new(vec![(DAEMON_CONTAINER.into(), daemon(OLD, "running"))]);
    host.note(Phase::Daemon, false);
    let folder = host.data.join("update-engine");
    let strays = [
        format!("{CANDIDATE}{ACTIVATION}.json"),
        ".engine-overlay-1".to_owned(),
        ".agent-state-1".to_owned(),
    ];
    for name in strays.iter().map(String::as_str).chain([
        "docker-compose.rollback-1.json",
        "docker-compose.engine-installer.yml",
    ]) {
        fs::write(folder.join(name), "{}").unwrap();
    }
    host.update().settle_interrupted().unwrap();
    let mut left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        // The run's own record stays.
        .filter(|name| !name.starts_with("update-run-"))
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "docker-compose.engine-installer.yml",
            "docker-compose.rollback-1.json"
        ]
    );
}

#[test]
fn a_docker_that_does_not_answer_keeps_the_note() {
    let host = Host::new(vec![]);
    host.note(Phase::Daemon, false);
    let mut update = host.update();
    let engine = host.engine.clone();
    update.command_script = Some(Box::new(move |args| {
        if args[0] == "info" {
            engine.lock().unwrap().answer(args)
        } else {
            (
                1,
                "dial unix /var/run/docker.sock: connect: no such file or directory".into(),
            )
        }
    }));
    let error = update.settle_interrupted().unwrap_err();
    assert!(error.message.contains("docker did not answer"), "{error}");
    assert_eq!(host.notes().len(), 1);
}

/// Whether the update lock that nobody unlocked is free within `wait`: a
/// program that another test started while `UpdateLock::shared` cleared
/// `FD_CLOEXEC` keeps an inherited copy of it until that program exits
/// (#2930).
#[cfg(unix)]
fn comes_free(data: &std::path::Path, wait: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    loop {
        if UpdateLock::acquire_in(data, None).is_ok() {
            return true;
        }
        if started.elapsed() > wait {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The repair's own commands hold the update lock too: one that outlives a
/// killed repair may still stop what the next run started. A question, which
/// changes nothing, does not hold it.
#[cfg(unix)]
#[test]
fn a_stop_that_outlived_its_repair_holds_the_lock() {
    let _alone = Turn::take(true);
    let free_wait = std::time::Duration::from_secs(15);
    let held_wait = std::time::Duration::from_secs(1);
    for (command, holds) in [("stop", true), ("inspect", false), ("exec", false)] {
        let host = Host::beside(vec![
            (DAEMON_CONTAINER.into(), daemon(OLD, "running")),
            (temporary(OLD, DAEMON_CONTAINER), daemon(NEW, "created")),
        ]);
        host.note(Phase::Daemon, false);
        let survivors = Arc::new(Mutex::new(vec![]));
        let (engine, started) = (host.engine.clone(), survivors.clone());
        let mut update = host.update();
        update.command_script = Some(Box::new(move |args| {
            if args[0] == command {
                let child = std::process::Command::new("sleep").arg("30").spawn();
                started.lock().unwrap().push(child.unwrap());
            }
            engine.lock().unwrap().answer(args)
        }));
        seams::set_cut_off(true);
        update.settle_interrupted().unwrap();
        seams::set_cut_off(false);
        assert!(!survivors.lock().unwrap().is_empty(), "{command}");
        let free = comes_free(&host.data, if holds { held_wait } else { free_wait });
        assert_eq!(free, !holds, "{command}");
        for child in survivors.lock().unwrap().iter_mut() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(comes_free(&host.data, free_wait));
    }
}

/// An update that ran to its end frees the lock, whatever its commands left
/// running: such a program may stay for days.
#[cfg(unix)]
#[test]
fn a_program_that_outlived_an_ended_update_does_not_hold_the_lock() {
    let _alone = Turn::take(true);
    let host = Host::beside(vec![]);
    let lock = UpdateLock::acquire_in(&host.data, None).unwrap();
    let mut left = {
        let _shared = lock.shared();
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap()
    };
    drop(lock);
    let free = UpdateLock::acquire_in(&host.data, None).is_ok();
    left.kill().unwrap();
    left.wait().unwrap();
    assert!(free);
}

/// A `docker compose up` that outlives its killed updater still works on the
/// containers, so the next run waits for it (on Windows it ends with the
/// updater, through its job).
#[cfg(unix)]
#[test]
fn a_compose_that_outlived_its_updater_holds_the_lock() {
    let _alone = Turn::take(true);
    let host = Host::beside(vec![]);
    let mut lock = Some(UpdateLock::acquire_in(&host.data, None).unwrap());
    let start = |seconds: &str| {
        std::process::Command::new("sleep")
            .arg(seconds)
            .spawn()
            .unwrap()
    };
    // A command that is no `up` does not take the lock with it.
    let mut other = start("30");
    let mut survivor = {
        let _shared = lock.as_ref().unwrap().shared();
        start("30")
    };
    let mut after = start("30");
    // The updater is killed: its descriptor closes, its pid file stays.
    let pid = host.data.join("update.lock.pid");
    let mut gone = start("0");
    let ended = gone.id();
    gone.wait().unwrap();
    seams::set_cut_off(true);
    lock.take();
    seams::set_cut_off(false);
    fs::write(&pid, format!("{ended}\n")).unwrap();
    let refused = || {
        UpdateLock::acquire_in(&host.data, None)
            .err()
            .expect("a held lock")
    };
    // Nothing says that this is a leftover Compose: it may be the newer
    // release's updater, which goes on without the one that started it.
    assert!(refused().message.starts_with(LOCK_HELD));
    host.note_alone(Phase::Daemon, false);
    assert!(refused().message.starts_with(LOCK_HELD));
    // The process that replaced the containers is gone as well.
    let note = host.notes().remove(0);
    let mut body: Value = serde_json::from_slice(&fs::read(&note).unwrap()).unwrap();
    assert_eq!(body["updater"], std::process::id());
    body["updater"] = json!(ended);
    fs::write(&note, body.to_string()).unwrap();
    let error = refused();
    assert!(error.message.starts_with(LEFT_BEHIND), "{error}");
    assert!(unattended::busy(&error));
    // The one that started a newer release's updater outlives it, and takes
    // the pid file along when it ends.
    fs::remove_file(&pid).unwrap();
    let error = refused();
    assert!(error.message.starts_with(LEFT_BEHIND), "{error}");
    survivor.kill().unwrap();
    survivor.wait().unwrap();
    assert!(comes_free(&host.data, std::time::Duration::from_secs(15)));
    for child in [&mut other, &mut after] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
