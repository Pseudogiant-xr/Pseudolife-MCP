//! `keeper` against a small Docker: containers with their volumes, no more.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};

use super::*;
use crate::cli::restore_cli::docker::{Input, Output};

#[derive(Default)]
struct Engine {
    containers: BTreeMap<String, Value>,
    volumes: Vec<String>,
    calls: Vec<String>,
    /// The command that fails, by how it starts.
    fails: Option<&'static str>,
    /// How many more commands are run; the caller is killed after them.
    lives: Option<usize>,
    /// The command that hangs until its time is up.
    hangs: Option<&'static str>,
    /// The path at which the PostgreSQL image declares a volume.
    declares: &'static str,
    /// Images saved from a container of Compose's.
    saved: Vec<&'static str>,
    /// Images that Docker no longer has, though a container may run on them.
    dropped: Vec<&'static str>,
    /// Another session, right before the keeper is created.
    meanwhile: Option<fn(&mut Engine)>,
    /// How often the stack was started; each gives its containers new ids.
    ups: usize,
    /// Volumes of the bank that a running keeper held and then none did.
    lost: Vec<String>,
}

fn container(image: &str, mounts: &[(&str, &str)]) -> Value {
    let mounts: Vec<Value> = mounts
        .iter()
        .map(|(name, at)| json!({"Type": "volume", "Name": name, "Destination": at}))
        .collect();
    json!({"Image": image, "Mounts": mounts, "State": {"Running": true},
        "Config": {"Labels": {}}, "HostConfig": {"RestartPolicy": {"Name": "unless-stopped"}}})
}

impl Engine {
    fn with_bank(bank: &str, image: &str) -> Self {
        let mut engine = Self {
            volumes: vec![bank.to_owned(), "state".to_owned()],
            declares: "/var/lib/postgresql",
            ..Self::default()
        };
        engine.up(bank, image);
        engine
    }

    fn up(&mut self, bank: &str, image: &str) {
        self.ups += 1;
        let pg = container(image, &[(bank, "/var/lib/postgresql")]);
        let daemon = container("daemon", &[("models", "/models"), ("state", "/data")]);
        for (name, mut made) in [(bank::PG_CONTAINER, pg), (bank::DAEMON_CONTAINER, daemon)] {
            made["Id"] = json!(format!("{name}{}", self.ups));
            self.containers.insert(name.to_owned(), made);
        }
    }

    fn down(&mut self) {
        self.containers.remove(bank::PG_CONTAINER);
        self.containers.remove(bank::DAEMON_CONTAINER);
    }

    /// `docker compose down` and `docker volume prune -a`.
    fn down_and_pruned(&mut self) {
        self.down();
        let held: Vec<String> = self.volumes.clone();
        self.volumes = held.into_iter().filter(|v| self.holds(v)).collect();
    }

    fn holds(&self, volume: &str) -> bool {
        let mut all = self.containers.values();
        all.any(|container| volumes(container, |_| true).contains(volume))
    }

    fn keepers(&self) -> Vec<&Value> {
        let all = self.containers.values();
        all.filter(|container| container["Config"]["Labels"][LABEL].is_string())
            .collect()
    }

    fn only(&self) -> &Value {
        let [keeper] = self.keepers()[..] else {
            panic!("{:?}", self.keepers())
        };
        assert_eq!(keeper["State"]["Running"], true);
        keeper
    }

    /// What running keepers hold of the volumes that the bank uses.
    fn protected(&self) -> BTreeSet<String> {
        let running = self.keepers().into_iter();
        let running = running.filter(|keeper| keeper["State"]["Running"] == true);
        let held: BTreeSet<String> = running.flat_map(|k| volumes(k, |_| true)).collect();
        let bank = [bank::PG_CONTAINER, bank::DAEMON_CONTAINER];
        let bank = bank.iter().filter_map(|name| self.containers.get(*name));
        let used: BTreeSet<String> = bank.flat_map(|c| volumes(c, |_| true)).collect();
        held.intersection(&used).cloned().collect()
    }

    /// The name of the container that `name` names, or whose id it is.
    fn named(&self, name: &str) -> Option<String> {
        let mut all = self.containers.iter();
        all.find(|(known, container)| *known == name || container["Id"] == name)
            .map(|(known, _)| known.clone())
    }

    fn answer(&mut self, args: &[&str]) -> Result<String, String> {
        let line = args.join(" ");
        if self.fails.is_some_and(|fails| line.starts_with(fails)) {
            // As Docker says it: the cause, then a hint or a summary.
            let more = match args[0] {
                "start" => "Error: failed to start containers: id",
                _ => "\nRun 'docker create --help' for more information",
            };
            return Err(format!("Error response from daemon: no\n{more}"));
        }
        match args {
            ["ps", "--all", "--quiet", "--no-trunc", "--filter", filter] => {
                assert_eq!(*filter, format!("label={LABEL}"));
                let ids = self
                    .keepers()
                    .into_iter()
                    .map(|k| k["Id"].as_str().unwrap());
                Ok(ids.collect::<Vec<_>>().join("\n"))
            }
            ["container", "inspect", name] => match self.named(name) {
                Some(name) => Ok(json!([self.containers[&name]]).to_string()),
                None => Err(format!("Error: No such container: {name}")),
            },
            ["image", "inspect", image] if self.dropped.contains(image) => Err(format!(
                "Error response from daemon: No such image: {image}"
            )),
            ["image", "inspect", image] => {
                let labels = match self.saved.contains(image) {
                    true => json!({COMPOSED: "1f"}),
                    false => Value::Null,
                };
                Ok(json!([{"Config": {"Labels": labels}}]).to_string())
            }
            ["volume", "inspect", name] => match self.volumes.iter().any(|v| v == name) {
                true => Ok("[{}]".to_owned()),
                false => Err(format!("Error: no such volume: {name}")),
            },
            ["rm", "--force", name] => {
                if let Some(name) = self.named(name) {
                    self.containers.remove(&name);
                }
                Ok(String::new())
            }
            ["start", name] => {
                let name = self.named(name).unwrap();
                self.containers.get_mut(&name).unwrap()["State"]["Running"] = json!(true);
                Ok(String::new())
            }
            ["create", rest @ ..] => {
                if let Some(meanwhile) = self.meanwhile.take() {
                    meanwhile(self);
                }
                let after = |flag: &str| {
                    let found = rest.windows(2).filter(|pair| pair[0] == flag);
                    found.map(|pair| pair[1].to_owned()).collect::<Vec<_>>()
                };
                let image = rest[rest.len() - 2];
                if self.dropped.contains(&image) {
                    return Err(format!(
                        "Error response from daemon: No such image: {image}"
                    ));
                }
                let mut made = container(image, &[]);
                if self.saved.contains(&image) {
                    made["Config"]["Labels"][COMPOSED] = json!("1f");
                }
                let declares = if image == "daemon" {
                    "/data"
                } else {
                    self.declares
                };
                let mounts = after("--mount");
                let covered = format!("dst={declares}");
                if !mounts
                    .iter()
                    .any(|m| m.split(',').any(|part| part == covered))
                {
                    let nameless =
                        json!({"Type": "volume", "Name": "nameless", "Destination": declares});
                    made["Mounts"].as_array_mut().unwrap().push(nameless);
                }
                for mount in mounts {
                    let part = |key: &str| {
                        let found = mount.split(',').find_map(|part| part.strip_prefix(key));
                        found.map(str::to_owned)
                    };
                    let Some(name) = part("src=") else { continue };
                    if !self.volumes.contains(&name) {
                        self.volumes.push(name.clone());
                    }
                    assert!(mount.contains(",readonly"), "{mount}");
                    made["Mounts"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"Type": "volume", "Name": name, "Destination": part("dst=")}));
                }
                for label in after("--label") {
                    let (key, value) = label.split_once('=').unwrap();
                    made["Config"]["Labels"][key] = json!(value);
                }
                made["HostConfig"]["RestartPolicy"]["Name"] = json!(after("--restart")[0]);
                let name = after("--name").remove(0);
                if self.containers.contains_key(&name) {
                    return Err(format!("Error: {name} is already in use"));
                }
                let id = format!("id{}", self.calls.len());
                made["Id"] = json!(id);
                made["Name"] = json!(format!("/{name}"));
                made["State"]["Running"] = json!(false);
                self.containers.insert(name, made);
                Ok(format!("{id}\n"))
            }
            _ => panic!("{line}"),
        }
    }
}

impl Docker for Engine {
    fn run_io(&mut self, args: &[String], _: Duration, _: Input<'_>, _: Output<'_>) -> Ran {
        if let Some(lives) = &mut self.lives {
            if *lives == 0 {
                return Ran {
                    code: 1,
                    ..Ran::default()
                };
            }
            *lives -= 1;
        }
        self.calls.push(args.join(" "));
        if self
            .hangs
            .is_some_and(|hangs| args.join(" ").starts_with(hangs))
        {
            return Ran {
                code: 1,
                failed: true,
                fault: Some("it did not finish within 1 minutes".to_owned()),
                ..Ran::default()
            };
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let before = self.protected();
        let answer = self.answer(&args);
        self.lost.extend(&before - &self.protected());
        match answer {
            Ok(text) => Ran {
                stdout: text.into_bytes(),
                ..Ran::default()
            },
            Err(text) => Ran {
                code: 1,
                stderr: text.into_bytes(),
                ..Ran::default()
            },
        }
    }
}

fn held(bank: &str, image: &str) -> Held {
    Held {
        volumes: BTreeSet::from([bank.to_owned(), "state".to_owned()]),
        image: image.to_owned(),
    }
}

#[test]
fn both_volumes_stay_held_while_the_stack_is_down() {
    let mut engine = Engine::with_bank("bank", "pg");
    let first = held("bank", "pg");
    let made = ensure_with(&mut engine);
    assert_eq!(made, Ok(Kept::Now(NAME.to_owned(), first)));
    let keeper = engine.only();
    assert!(!engine.holds("nameless"));
    assert_eq!(keeper["HostConfig"]["RestartPolicy"]["Name"], "always");
    // The installers of earlier releases let only the stack's containers hold
    // its volumes. Compose goes by the other label, and leaves this one alone.
    let labels = &keeper["Config"]["Labels"];
    assert_eq!(labels["com.docker.compose.project"], "pseudolife-mcp");
    assert_eq!(labels["com.docker.compose.service"], "");
    assert!(labels["com.docker.compose.config-hash"].is_null());
    engine.down();
    assert!(engine.holds("bank") && engine.holds("state"));
    engine.calls.clear();
    // An update while the stack is down leaves it as it is.
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Nothing));
    assert!(engine.holds("bank") && engine.holds("state"));
    engine.up("bank", "pg");
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
    let mut calls = engine.calls.iter();
    assert!(calls.all(|call| call.contains("inspect") || call.starts_with("ps ")));
}

/// `docker compose down`, as Compose does it: every container of the project
/// that carries its own label goes.
fn composed_down(engine: &mut Engine) {
    engine.down();
    engine
        .containers
        .retain(|_, container| container["Config"]["Labels"][COMPOSED].is_null());
}

#[test]
fn it_is_never_made_from_an_image_that_compose_takes_for_its_own() {
    // The installer went back to the copy of PostgreSQL it had saved.
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.saved = vec!["pg-copy"];
    engine.up("bank", "pg-copy");
    let next = ensure_with(&mut engine);
    assert!(matches!(next, Ok(Kept::Now(..))), "{next:?}");
    assert!(holds(engine.only(), &held("bank", "daemon")));
    assert!(!engine.holds("nameless"));
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
    composed_down(&mut engine);
    assert!(engine.holds("bank") && engine.holds("state"));

    // Back on an image of a release, PostgreSQL's is used again.
    engine.up("bank", "pg");
    ensure_with(&mut engine).unwrap();
    assert!(holds(engine.only(), &held("bank", "pg")));

    // With no image to make it from, the user hears so; the one there stays.
    engine.saved = vec!["pg-copy", "daemon"];
    engine.up("bank", "pg-copy");
    let done = said(ensure_with(&mut engine));
    assert!(
        done.failed && done.line.contains("NOT protected") && done.line.contains("saved from"),
        "{}",
        done.line
    );
    assert!(engine.lost.is_empty() && engine.only()["Image"] == "pg");
}

/// The image of PostgreSQL 16 declares its volume elsewhere than that of 18.
#[test]
fn a_second_run_changes_nothing_with_either_image() {
    for declares in ["/var/lib/postgresql", "/var/lib/postgresql/data"] {
        let mut engine = Engine::with_bank("bank", "pg");
        engine.declares = declares;
        ensure_with(&mut engine).unwrap();
        assert!(!engine.holds("nameless"), "{declares}");
        assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
    }
    // Nor with one that declares a volume at a path of its own.
    let mut engine = Engine::with_bank("bank", "pg");
    engine.declares = "/other";
    ensure_with(&mut engine).unwrap();
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
}

#[test]
fn one_that_was_removed_or_stopped_comes_back() {
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.containers.get_mut(NAME).unwrap()["State"]["Running"] = json!(false);
    assert!(matches!(ensure_with(&mut engine), Ok(Kept::Now(..))));
    assert!(holds(engine.only(), &held("bank", "pg")));
    remove_with(&mut engine).unwrap();
    let again = ensure_with(&mut engine);
    assert_eq!(again, Ok(Kept::Now(NAME.to_owned(), held("bank", "pg"))));
    // With only half of the stack there is nothing to go by: none is made,
    // and one that is there keeps both volumes.
    for half in [bank::PG_CONTAINER, bank::DAEMON_CONTAINER] {
        engine.containers.remove(half);
        assert_eq!(ensure_with(&mut engine), Ok(Kept::Nothing), "{half}");
        assert!(holds(engine.only(), &held("bank", "pg")), "{half}");
        remove_with(&mut engine).unwrap();
        assert_eq!(ensure_with(&mut engine), Ok(Kept::Nothing), "{half}");
        assert!(engine.keepers().is_empty(), "{half}");
        engine.up("bank", "pg");
        ensure_with(&mut engine).unwrap();
    }
}

#[test]
fn it_follows_the_bank_to_another_volume_or_image_without_a_gap() {
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    let second = format!("{NAME}-2");
    let changes = [
        ("bank-pg18", "pg", second.as_str()),
        ("bank-pg18", "pg2", NAME),
    ];
    for (bank, image, name) in changes {
        engine.volumes.push(bank.to_owned());
        engine.up(bank, image);
        let next = ensure_with(&mut engine);
        assert_eq!(next, Ok(Kept::Now(name.to_owned(), held(bank, image))));
        assert!(holds(engine.only(), &held(bank, image)) && !engine.holds("bank"));
    }
    assert!(engine.lost.is_empty());
}

#[test]
fn a_replacement_that_fails_leaves_the_old_one() {
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.up("bank", "pg2");
    for step in ["create", "start"] {
        engine.fails = Some(step);
        assert!(ensure_with(&mut engine).is_err());
        assert_eq!(engine.only()["Image"], "pg");
    }
    // An old one that cannot be removed is left to the next run.
    engine.fails = Some("rm");
    assert!(matches!(ensure_with(&mut engine), Ok(Kept::Now(..))));
    assert_eq!(engine.keepers().len(), 2);
    engine.fails = None;
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
    assert_eq!(engine.only()["Image"], "pg2");
}

/// A replacement killed after any of its commands, then a run that is killed
/// too or fails: whatever a container that runs held of the bank's volumes,
/// one that runs still holds. The next run finishes it.
#[test]
fn runs_that_are_cut_off_or_fail_never_let_the_volumes_go() {
    let two_there = std::cell::Cell::new(false);
    let failures = [
        None,
        Some("volume"),
        Some("create"),
        Some("start"),
        Some("rm"),
    ];
    for (bank, image) in [("bank", "pg2"), ("bank-pg18", "pg"), ("bank-pg18", "pg2")] {
        for (first, second) in (0..15).flat_map(|first| (0..15).map(move |second| (first, second)))
        {
            for fails in failures {
                let mut engine = Engine::with_bank("bank", "pg");
                ensure_with(&mut engine).unwrap();
                engine.volumes.push(bank.to_owned());
                engine.up(bank, image);
                engine.lives = Some(first);
                let _ = ensure_with(&mut engine);
                two_there.set(two_there.get() || engine.keepers().len() == 2);
                engine.lives = Some(second);
                engine.fails = fails;
                let _ = ensure_with(&mut engine);
                let case = format!("{bank} {image} {first} {second} {fails:?}");
                assert!(engine.lost.is_empty(), "{case}: {:?}", engine.lost);
                (engine.lives, engine.fails) = (None, None);
                ensure_with(&mut engine).unwrap();
                assert!(holds(engine.only(), &held(bank, image)), "{case}");
                assert!(engine.lost.is_empty(), "{case}: {:?}", engine.lost);
            }
        }
    }
    assert!(two_there.get());
}

#[derive(Clone)]
struct Shared(Arc<Mutex<Engine>>);

impl Docker for Shared {
    fn run_io(&mut self, args: &[String], t: Duration, i: Input<'_>, o: Output<'_>) -> Ran {
        std::thread::sleep(Duration::from_millis(1));
        self.0.lock().unwrap().run_io(args, t, i, o)
    }
}

#[test]
fn runs_at_the_same_time_take_turns() {
    let home = crate::cli::update::seams::private_scratch("keep-volumes").unwrap();
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.up("bank", "pg2");
    let shared = Shared(Arc::new(Mutex::new(engine)));
    let done: Vec<Done> = std::thread::scope(|threads| {
        let runs: Vec<_> = (0..6)
            .map(|_| {
                let (mut docker, home) = (shared.clone(), &home);
                threads.spawn(move || unless_off(&mut docker, home))
            })
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    assert!(done.iter().all(|done| !done.failed), "{done:?}");
    assert_eq!(done.iter().filter(|done| done.changed).count(), 1);
    let engine = shared.0.lock().unwrap();
    assert_eq!(engine.only()["Image"], "pg2");
    assert_eq!(
        engine
            .calls
            .iter()
            .filter(|call| call.starts_with("create"))
            .count(),
        2
    );
    drop(engine);

    // One that does not get its turn says so and changes nothing.
    let refused = locked(&home, Duration::ZERO, || {
        locked(&home, Duration::ZERO, || ()).unwrap_err()
    });
    assert!(refused.unwrap().contains("another install or update"));
    fs::remove_dir_all(home).unwrap();
}

/// A more exact mount decides where PostgreSQL's data lies.
#[test]
fn a_bank_in_a_volume_below_another_one_is_held_too() {
    let mut engine = Engine::with_bank("bank", "pg");
    engine.volumes.push("cluster".to_owned());
    let mounts = [
        ("bank", "/var/lib/postgresql"),
        ("cluster", "/var/lib/postgresql/18/docker"),
    ];
    let pg = container("pg", &mounts);
    engine.containers.insert(bank::PG_CONTAINER.to_owned(), pg);
    ensure_with(&mut engine).unwrap();
    engine.down();
    assert!(["bank", "cluster", "state"].iter().all(|v| engine.holds(v)));
    assert!(!engine.holds("models"));
}

#[test]
fn a_volume_that_is_gone_is_never_made_anew() {
    let mut engine = Engine::with_bank("bank", "pg");
    engine.volumes.retain(|volume| volume != "bank");
    let done = ensure_with(&mut engine);
    assert!(done.unwrap_err().contains("bank is not there"));
    assert!(!engine.volumes.contains(&"bank".to_owned()));
    assert!(!engine.containers.contains_key(NAME));
}

/// Docker makes an empty volume where one is missing. Another session that
/// takes the stack down and prunes after the volumes were seen must not get
/// "protected" for the empty ones.
#[test]
fn volumes_pruned_while_it_is_made_are_not_called_protected() {
    let others: [fn(&mut Engine); 2] = [Engine::down_and_pruned, |engine| {
        engine.down_and_pruned();
        engine
            .volumes
            .extend(["bank".to_owned(), "state".to_owned()]);
        engine.up("bank", "pg");
    }];
    for meanwhile in others {
        let mut engine = Engine::with_bank("bank", "pg");
        engine.meanwhile = Some(meanwhile);
        let done = said(ensure_with(&mut engine));
        assert!(done.failed && !done.changed, "{}", done.line);
        assert!(done.line.contains("NOT protected"), "{}", done.line);
        assert!(
            done.line.contains("see that your memory is there"),
            "{}",
            done.line
        );
        // Once the user has looked, it goes on with what the bank uses.
        engine.up("bank", "pg");
        ensure_with(&mut engine).unwrap();
        assert!(holds(engine.only(), &held("bank", "pg")));
    }
    // One that held other volumes before stays while that is not known.
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.volumes.push("copy".to_owned());
    engine.up("copy", "pg");
    engine.meanwhile = Some(Engine::down_and_pruned);
    assert!(ensure_with(&mut engine).is_err());
    assert!(engine.holds("bank") && engine.volumes.contains(&"bank".to_owned()));
    // A stack that is only recreated keeps its volumes, and loses nothing.
    let mut engine = Engine::with_bank("bank", "pg");
    engine.meanwhile = Some(|engine| engine.up("bank", "pg"));
    assert!(ensure_with(&mut engine).is_err());
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
}

/// A build that moves an image's last name can leave PostgreSQL running on
/// one that Docker no longer has.
#[test]
fn an_image_that_docker_dropped_is_passed_over() {
    let mut engine = Engine::with_bank("bank", "pg");
    engine.dropped = vec!["pg"];
    let kept = ensure_with(&mut engine);
    assert_eq!(kept, Ok(Kept::Now(NAME.to_owned(), held("bank", "daemon"))));
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Already));
    // The one made before that moves over without a gap.
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.dropped = vec!["pg"];
    ensure_with(&mut engine).unwrap();
    assert!(holds(engine.only(), &held("bank", "daemon")) && engine.lost.is_empty());
    // With no image to use, it says so, and leaves what is there.
    for (dropped, saved) in [(vec!["pg", "daemon"], vec![]), (vec!["pg"], vec!["daemon"])] {
        (engine.dropped, engine.saved) = (dropped, saved);
        let done = said(ensure_with(&mut engine));
        assert!(
            done.failed && done.line.contains("Docker no longer has"),
            "{}",
            done.line
        );
        assert_eq!(engine.keepers().len(), 1);
    }
    // A Docker that fails is not an image that is gone.
    let mut engine = Engine::with_bank("bank", "pg");
    engine.fails = Some("image inspect pg");
    assert!(ensure_with(&mut engine).is_err());
    assert!(engine.keepers().is_empty());
}

#[test]
fn a_bank_in_folders_of_the_host_has_nothing_to_hold() {
    let mut engine = Engine::with_bank("bank", "pg");
    for container in engine.containers.values_mut() {
        for mount in container["Mounts"].as_array_mut().unwrap() {
            mount["Type"] = json!("bind");
        }
    }
    assert_eq!(ensure_with(&mut engine), Ok(Kept::Nothing));
}

#[test]
fn another_ones_container_of_that_name_is_left_alone() {
    let mut engine = Engine::with_bank("bank", "pg");
    engine
        .containers
        .insert(NAME.to_owned(), container("theirs", &[]));
    let refused = ensure_with(&mut engine).unwrap_err();
    assert!(refused.contains("already in use"), "{refused}");
    assert_eq!(remove_with(&mut engine), Ok(false));
    assert_eq!(engine.containers[NAME]["Image"], "theirs");
}

#[test]
fn removing_it_lets_the_volumes_go_and_deletes_none() {
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    engine.down();
    assert_eq!(remove_with(&mut engine), Ok(true));
    assert!(!engine.holds("bank") && engine.volumes.len() == 2);
    assert_eq!(remove_with(&mut engine), Ok(false));
}

#[test]
fn the_users_no_is_saved_before_the_container_goes() {
    let home = crate::cli::update::seams::private_scratch("keep-volumes").unwrap();
    let mut engine = Engine::with_bank("bank", "pg");
    ensure_with(&mut engine).unwrap();
    // A folder that takes no file: nothing changes, and the exit code says so.
    let blocked = home.join("file");
    fs::write(&blocked, "x").unwrap();
    let (line, code) = switch(&mut engine, &blocked, false);
    assert!(code == 1 && line.contains("nothing was changed"), "{line}");
    assert!(engine.containers.contains_key(NAME));

    let (line, code) = switch(&mut engine, &home, false);
    assert!(code == 0 && line.contains("is removed"), "{line}");
    assert!(home.join(OFF).exists() && !engine.containers.contains_key(NAME));
    // The next installer or update leaves it at that.
    let done = unless_off(&mut engine, &home);
    assert!(!done.changed && !done.failed && done.line.contains("switched off here"));
    assert!(!engine.containers.contains_key(NAME));
    let (line, code) = switch(&mut engine, &home, true);
    assert!(code == 0 && line.contains(TURN_OFF), "{line}");
    assert!(!home.join(OFF).exists() && engine.containers.contains_key(NAME));

    // A Docker that refuses: the choice stands, and the line says what is left.
    engine.fails = Some("rm");
    let (line, code) = switch(&mut engine, &home, false);
    assert!(code == 1 && line.ends_with(TURN_OFF), "{line}");
    assert!(home.join(OFF).exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_docker_that_refuses_is_not_one_that_does_not_answer() {
    let said = |stderr: &str| {
        why(&Ran {
            code: 1,
            stderr: stderr.into(),
            ..Ran::default()
        })
    };
    for refusal in [
        "Error response from daemon: Conflict. The name is in use",
        "Error: no such volume: bank",
    ] {
        assert_eq!(
            said(&format!("{refusal}\n\nRun 'docker create --help'")),
            refusal
        );
    }
    // Its address is not for a message or a log.
    assert_eq!(
        said(
            "failed to connect to the docker API at unix:///run/user/x.sock: connect: no such file or directory"
        ),
        "Docker does not answer (failed to connect to the docker API at ...: no such file or directory); is it running?"
    );
    assert_eq!(said(""), "docker failed without a reason");
}

#[test]
fn a_failure_says_why_and_what_to_run() {
    let mut engine = Engine::with_bank("bank", "pg");
    for step in ["create", "start"] {
        engine.fails = Some(step);
        let done = said(ensure_with(&mut engine));
        assert!(done.failed && !done.changed && done.line.ends_with(TURN_ON));
        let cause = "-a: Error response from daemon: no. Then run";
        assert!(done.line.contains(cause), "{}", done.line);
    }
    engine.fails = None;
    engine.hangs = Some("create");
    let done = said(ensure_with(&mut engine));
    assert!(
        done.failed
            && done
                .line
                .contains("-a: a docker command failed: it did not finish within"),
        "{}",
        done.line
    );
    engine.hangs = None;
    let done = said(ensure_with(&mut engine));
    assert!(done.changed && done.line.contains("bank and state") && done.line.ends_with(TURN_OFF));
    let done = said(ensure_with(&mut engine));
    assert!(!done.changed && !done.failed && done.line.contains("nothing changed"));
}
