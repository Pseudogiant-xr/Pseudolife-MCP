#![cfg(unix)]
use super::*;
use serde_json::json;

/// `docker version` shows more only of a Docker that did not take the command.
#[test]
fn the_cause_that_docker_gives_comes_with_a_way_to_the_rest() {
    for (said, told) in [
        (
            "Error response from daemon: remove a_b: volume is in use - [1]",
            "Error response from daemon: remove ...",
        ),
        (
            "Error response from daemon: client version 1.43 is too old. Minimum supported API version is 1.44",
            "Error response from daemon: client version ...; docker version shows the rest",
        ),
        (
            "WARNING: x\nCannot connect to the Docker daemon at unix:///x.sock. Is the docker daemon running?",
            "Cannot connect to the Docker daemon at ...; docker version shows the rest",
        ),
        ("command timed out", "command timed out"),
        ("", "docker version shows why"),
    ] {
        assert_eq!(cause(said), told, "{said}");
    }
}

/// The volumes that a Compose file declares, each with whether it is external.
fn declared(text: &str) -> Vec<(String, bool)> {
    let mut found: Vec<(String, bool)> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if !line.starts_with([' ', '#']) && !line.is_empty() {
            inside = line == "volumes:";
        } else if inside && !line.trim_start().starts_with('#') {
            match line.strip_prefix("  ") {
                Some(name) if !name.starts_with(' ') => {
                    let name = name.split(':').next().unwrap();
                    found.push((name.to_owned(), false));
                }
                Some(more) if more.trim() == "external: true" => {
                    found.last_mut().unwrap().1 = true;
                }
                _ => {}
            }
        }
    }
    found
}

/// Compose puts its labels on the volumes it makes itself. Those that hold
/// memory are external, so no label can ever name one as downloaded files.
#[test]
fn only_the_downloaded_models_are_composes_own_volumes() {
    let files = [
        include_str!("../../../../../ops/docker-compose.yml"),
        include_str!("../../../../../ops/docker-compose.ghcr.yml"),
        include_str!("../../../../../ops/docker-compose.rust-daemon.yml"),
        include_str!("../../../../../ops/docker-compose.rust-ghcr.yml"),
        include_str!("../../../../../ops/docker-compose.stack.yml"),
        include_str!("../../../../../ops/docker-compose.stack-extractor.yml"),
    ];
    let mut own = BTreeSet::new();
    let mut external = BTreeSet::new();
    for (name, elsewhere) in files.iter().flat_map(|file| declared(file)) {
        if elsewhere {
            external.insert(name);
        } else {
            own.insert(name);
        }
    }
    assert_eq!(own, BTreeSet::from(MODELS.map(str::to_owned)));
    assert!(
        external.contains("pseudolife_pgdata") && external.contains("pseudolife_data"),
        "{external:?}"
    );
}

fn container(project: Option<&str>, folder: &str) -> Value {
    json!({
        "Name": "/pseudolife-mcp-daemon",
        "Config": {"Labels": {
            PROJECT_LABEL: project,
            "com.docker.compose.project.working_dir": folder,
            FILES_LABEL: "/c/data/update-engine/docker-compose.engine.json",
        }},
    })
}

#[test]
fn a_container_of_another_stack_or_user_is_left_alone() {
    let mine = |_: &Path| None;
    assert_eq!(
        foreign(&container(Some(PROJECT), "/c/ops"), false, mine),
        None
    );
    let why = foreign(&container(Some("portainer-7"), "/c/ops"), false, mine).unwrap();
    assert!(why.contains("the stack portainer-7"), "{why}");
    assert!(foreign(&container(None, "/c/ops"), false, mine).is_some());
    let why = foreign(&container(Some(PROJECT), "/c/ops"), false, |_| {
        Some("which belongs to another user".into())
    });
    assert!(why.unwrap().contains("started from /c/ops, which belongs"));
    // A checkout that was deleted says nothing against it.
    assert_eq!(theirs(Path::new("/no/such/folder")), None);
    assert_eq!(theirs(&std::env::temp_dir().join(".")).is_some(), {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(std::env::temp_dir()).unwrap().uid()
            != rustix::process::geteuid().as_raw()
    });
}

/// The Python updater kept the files that it started PostgreSQL with in a
/// folder for each version.
#[test]
fn the_files_of_an_older_updater_are_ours() {
    let ours = |file: &str| our_compose_file(Path::new(file), false);
    let folder = "/home/<user>/.pseudolife-mcp/compose";
    assert!(ours(&format!(
        "{folder}/0.27.0-0123456789ab/docker-compose.yml"
    )));
    assert!(!ours(&format!("{folder}/0.27.0-mine/docker-compose.yml")));
    assert!(!ours(
        "/stacks/compose/0.27.0-0123456789ab/docker-compose.yml"
    ));
}

/// A bank opens only on the libraries that its text indexes were made with.
#[test]
fn only_a_postgresql_like_ours_is_opened_by_the_installer() {
    let identity = include_str!("../../../../../ops/pg-image-identity.json");
    let facts = &serde_json::from_str::<Value>(identity).unwrap()["facts"];
    assert_eq!(facts["os"], "debian");
    assert_eq!(facts["pg_major"], RELEASED.0);
    assert_eq!(facts["os_version"], RELEASED.1);
    let said = |version: &str| {
        let mounts = json!([{"Type": "volume", "Name": "b", "Destination": "/var/lib/postgresql"}]);
        let env = [format!("PG_VERSION={version}")];
        other_libraries(&[json!({"Mounts": mounts, "Config": {"Env": env}})])
    };
    for ours in ["18.7-1.pgdg12+2", "18.0-1.pgdg120+1", "18~rc1-1.pgdg12+1"] {
        assert_eq!(said(ours), None, "{ours}");
    }
    for (other, why) in [
        ("18.7-1.pgdg13+5", "version 18 on Debian 13,"),
        ("18.0-1.pgdg130+1", "version 18 on Debian 13,"),
        ("17.6-1.pgdg12+1", "version 17 on Debian 12,"),
        ("18.7", "could not be read"),
        ("", "could not be read"),
    ] {
        assert!(said(other).unwrap().contains(why), "{other}");
    }
    // A database at another place has no container here.
    assert_eq!(other_libraries(&[json!({"Mounts": []})]), None);
}

#[test]
fn a_settings_file_gives_back_the_password_it_was_given() {
    assert_eq!(quoted("abc-1_2").unwrap(), "abc-1_2");
    for value in ["a b", "a$b", "a#b", "\"", "\\"] {
        assert_eq!(quoted(value).unwrap(), format!("'{value}'"));
    }
    assert!(quoted("it's").is_err() && quoted("a\nb").is_err());
}

/// `update --checkout` deletes one of the files that it started the bank with.
/// What it accepted says the same; without it there is no command.
#[test]
fn a_bank_built_here_keeps_the_command_that_starts_it() {
    let checkout = std::env::temp_dir().join(format!("pl-start-{}", uuid::Uuid::new_v4()));
    let engine = checkout.join("data/update-engine");
    let ops = checkout.join("ops");
    std::fs::create_dir_all(&engine).unwrap();
    std::fs::create_dir(&ops).unwrap();
    for file in ["docker-compose.yml", ".env"] {
        std::fs::write(ops.join(file), "").unwrap();
    }
    let started = engine.join("docker-compose.engine-candidate.json");
    let accepted = engine.join("docker-compose.engine.json");
    let record = || {
        let labels = json!({
            FILES_LABEL: format!("{},{}", ops.join("docker-compose.yml").display(), started.display()),
            "com.docker.compose.project.environment_file": ops.join(".env"),
            engine::CHECKOUT_LABEL: checkout,
            engine::ACTIVATION_LABEL: "a1",
        });
        describe(&[json!({"Config": {"Labels": labels}})])
    };
    let accept = |mark: &str| {
        let labels = json!({engine::ACTIVATION_LABEL: mark});
        let text = json!({"services": {"pseudolife-daemon": {"labels": labels}}});
        std::fs::write(&accepted, text.to_string()).unwrap();
    };
    assert_eq!(record().start, None);
    accept("another start");
    assert_eq!(record().start, None);
    accept("a1");
    assert_eq!(record().checkout.as_ref(), Some(&checkout));
    let command = |engine: &Path| {
        format!(
            "docker compose -p {PROJECT} -f '{}' -f '{}' --env-file '{}' up -d --no-build --pull never",
            ops.join("docker-compose.yml").display(),
            engine.display(),
            ops.join(".env").display()
        )
    };
    assert_eq!(record().start, Some(command(&accepted)));
    std::fs::write(&started, "{}").unwrap();
    assert_eq!(record().start, Some(command(&started)));
    std::fs::remove_file(ops.join(".env")).unwrap();
    assert_eq!(record().start, None);
    std::fs::remove_dir_all(checkout).unwrap();
}

/// A backup counts only for the run of the bank that it was made of.
#[test]
fn a_backup_from_before_the_bank_ran_again_counts_for_nothing() {
    let postgres = |id: &str, started: &str, running: bool| {
        json!({
            "Id": id,
            "State": {"Running": running, "StartedAt": started},
            "Mounts": [{"Type": "volume", "Name": "b", "Destination": "/var/lib/postgresql"}],
        })
    };
    let backup = Backup::of(&[postgres("a", "1", true)]).unwrap();
    assert!(backup.still_holds(&[postgres("a", "1", false)]));
    assert!(backup.still_holds(&[]));
    for later in [
        postgres("a", "2", false),
        postgres("b", "1", false),
        postgres("a", "1", true),
    ] {
        assert!(!backup.still_holds(&[later]));
    }
}

/// The command quotes what it names, so the folder is looked for as quoted.
#[test]
fn a_command_mentions_a_folder_with_any_letter_in_it() {
    for folder in [
        "/home/a/.data",
        "/home/O'Brien/it s",
        "/home/O\u{2019}Brien/x",
    ] {
        let file = Path::new(folder).join("an engine.yml");
        let command = format!("docker compose -f {} up -d", quote(&file));
        assert!(mentions(&command, Path::new(folder)), "{command}");
        assert!(!mentions(&command, Path::new("/home/b")), "{command}");
    }
}

/// PowerShell reads four more letters as a quote.
#[test]
fn a_path_for_powershell_keeps_every_quote() {
    for (path, word) in [
        (r"C:\a b\c", r"'C:\a b\c'"),
        (r"C:\O'Brien", r"'C:\O''Brien'"),
        ("O\u{2019}Brien", "'O\u{2019}\u{2019}Brien'"),
        (
            "\u{2018}\u{201A}\u{201B}",
            "'\u{2018}\u{2018}\u{201A}\u{201A}\u{201B}\u{201B}'",
        ),
        ("\u{201C}$HOME`", "'\u{201C}$HOME`'"),
    ] {
        assert_eq!(for_powershell(path), word);
    }
}
