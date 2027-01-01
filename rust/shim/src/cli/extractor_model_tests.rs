use super::*;
use crate::cli::update::Options;
use std::sync::{Arc, Mutex};

const NEW_IMAGE: &str = "ghcr.io/ggml-org/llama.cpp:server-b12767@sha256:b2";

/// A Docker whose extractor still runs in the image an older release built.
struct Docker {
    data: std::path::PathBuf,
    calls: Vec<String>,
    config: Value,
    old: Option<&'static str>,
    has_new: bool,
    pulls: bool,
    /// What the copy ends with, and says.
    copy: (i32, &'static str),
    fetch: i32,
    /// Its container's state: absent, stopped or running.
    running: Option<bool>,
    ready: bool,
    answer: &'static str,
    version: &'static str,
    cache: Option<Value>,
    back: i32,
    /// Docker calls that end with this text get no answer.
    silent: Option<&'static str>,
    /// Ctrl+C arrives during the call that contains this text.
    cancel: Option<&'static str>,
}

thread_local!(static CANCELLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

pub(super) fn cancelled() -> bool {
    CANCELLED.get()
}

const CLAIMS: &str = r#"{"choices":[{"message":{"content":"{\"claims\":[{\"entity\":\"deploy target\",\"value\":\"prod-eu\"}]}"}}]}"#;

impl Docker {
    fn new() -> Self {
        Self {
            data: crate::cli::update::seams::temp_root().join(format!(
                "pseudolife-extractor-{}",
                uuid::Uuid::new_v4().simple()
            )),
            calls: vec![],
            config: json!({
                "name": "pseudolife-mcp",
                "services": {SERVICE: {
                    "image": NEW_IMAGE,
                    "volumes": [{"type": "volume", "source": "pseudolife_extractor_model", "target": STORE}],
                }},
            }),
            old: Some("sha256:old"),
            has_new: false,
            pulls: true,
            copy: (0, ""),
            fetch: 0,
            running: Some(true),
            ready: true,
            answer: CLAIMS,
            version: "29.1.0",
            cache: Some(json!([])),
            back: 0,
            silent: None,
            cancel: None,
        }
    }
    /// The step that the next run would find if this one ended now.
    fn noted(&self) -> String {
        std::fs::read_to_string(self.data.join("extractor-move")).unwrap_or_default()
    }
    fn act(&mut self, args: &[String]) -> (i32, String) {
        let line = args.join(" ");
        self.calls.push(line.clone());
        let keep = line.contains("docker-compose.keep-extractor.yml");
        let ok = |text: &str| (0, text.to_owned());
        let done = |code: i32| (code, String::new());
        if self.cancel.is_some_and(|text| line.contains(text)) {
            CANCELLED.set(true);
        }
        if CANCELLED.get() {
            return done(130);
        }
        if self.silent.is_some_and(|text| line.ends_with(text)) {
            return (1, "Cannot connect to the Docker daemon".into());
        }
        match args[0].as_str() {
            "compose" if line.ends_with("config --format json") => ok(&self.config.to_string()),
            "compose" if line.ends_with("ps -a -q pseudolife-extractor") => {
                ok(if self.running.is_some() { "c1\n" } else { "" })
            }
            "compose" if line.ends_with(" copy") => {
                assert!(keep, "the old image copies its model: {line}");
                assert!(["copying", "replacing"].contains(&self.noted().as_str()));
                (self.copy.0, self.copy.1.into())
            }
            "compose" if line.ends_with(" fetch") => {
                assert!(!keep, "the new image downloads: {line}");
                done(self.fetch)
            }
            "compose" if line.contains(" pull ") => {
                self.has_new = self.pulls;
                done(i32::from(!self.pulls))
            }
            "compose" if line.contains(" up -d --no-deps --no-build ") => {
                assert_eq!(self.noted(), "replacing");
                self.running = Some(true);
                done(if keep { self.back } else { 0 })
            }
            "image" if args[1] == "inspect" => {
                let id = match args.last().unwrap().as_str() {
                    OLD_IMAGE => self.old,
                    _ => self.has_new.then_some("sha256:new"),
                };
                id.map_or((1, "No such image".into()), ok)
            }
            "image" if args[1] == "rm" => {
                assert_eq!(self.noted(), "clearing");
                done(0)
            }
            "inspect" => ok(&json!([{"State": {"Running": self.running}}]).to_string()),
            "exec" if line.ends_with("/health") => done(i32::from(!self.ready)),
            "exec" => ok(self.answer),
            "logs" => ok("noise\nextractor model: it is broken\n"),
            "ps" => ok("oneoff\n"),
            "rm" => done(0),
            "version" => ok(self.version),
            "system" => self.cache.as_ref().map_or(done(1), |c| ok(&c.to_string())),
            "builder" => done(0),
            _ => panic!("unexpected: docker {line}"),
        }
    }
}

struct Ran {
    outcome: Result<Outcome, String>,
    /// The calls that change something, in order.
    changes: Vec<String>,
    said: String,
    /// The step noted for the next run; empty without a note.
    noted: String,
}

fn run_in(docker: Docker, installer: bool, noted: &str) -> Ran {
    let data = docker.data.clone();
    std::fs::create_dir(&data).unwrap();
    if !noted.is_empty() {
        write_atomic(&data.join("extractor-move"), noted.as_bytes()).unwrap();
    }
    CANCELLED.set(false);
    let docker = Arc::new(Mutex::new(docker));
    let mut update = Update::new(Options {
        as_json: true,
        ..Options::default()
    });
    let answering = docker.clone();
    update.command_script = Some(Box::new(move |args| answering.lock().unwrap().act(args)));
    let outcome = Move {
        compose: &words("-p pseudolife-mcp -f base.yml"),
        env: &Environment::new(),
        data: &data,
        installer,
    }
    .run(&mut update);
    let looks = [
        "config --format json",
        " inspect ",
        "ps -a",
        "inspect ",
        "logs ",
        "version ",
        "system df",
    ];
    let changes = docker
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|call| !looks.iter().any(|look| call.contains(look)))
        .map(|call| {
            // The base files and the overlay by one word each.
            let call = call.replace("compose -p pseudolife-mcp -f base.yml", "new");
            match call.split_once("docker-compose.keep-extractor.yml ") {
                Some((_, rest)) => format!("old {rest}"),
                None => call,
            }
        })
        .map(|call| call.split(" curl").next().unwrap().to_owned())
        .collect();
    let noted = docker.lock().unwrap().noted();
    let _ = std::fs::remove_dir_all(&data);
    Ran {
        outcome,
        changes,
        said: update.report.steps.join("\n"),
        noted,
    }
}

fn updated(change: impl FnOnce(&mut Docker)) -> Ran {
    let mut docker = Docker::new();
    change(&mut docker);
    run_in(docker, false, "")
}

fn installed(change: impl FnOnce(&mut Docker)) -> Ran {
    let mut docker = Docker::new();
    change(&mut docker);
    run_in(docker, true, "")
}

const COPY: &str =
    "old run --rm --no-deps -T --label com.pseudolife.extractor-move=1 pseudolife-extractor copy";
const FETCH: &str =
    "new run --rm --no-deps -T --label com.pseudolife.extractor-move=1 pseudolife-extractor fetch";
const PULL: &str = "new pull -q pseudolife-extractor";
const UP: &str = "new up -d --no-deps --no-build pseudolife-extractor";
const BACK: &str = "old up -d --no-deps --no-build pseudolife-extractor";
/// The health question and the extraction request.
const ASKED: &str = "exec c1";
const GONE: [&str; 2] = ["rm oneoff", "image rm pseudolife-extractor:gemma4-e4b"];

fn record(id: &str, text: &str, size: &str) -> Value {
    json!({"ID": id, "Description": text, "Size": size, "InUse": "false"})
}

#[test]
fn the_model_is_copied_and_the_old_image_goes_after_the_new_one_answered() {
    let ran = updated(|_| {});
    assert_eq!(ran.outcome, Ok(Outcome::Moved));
    let mut expected = vec![COPY, PULL, UP, ASKED, ASKED];
    expected.extend(GONE);
    assert_eq!(ran.changes, expected);
    assert_eq!(ran.noted, "");
    assert!(!ran.said.contains("WARNING"), "{}", ran.said);
    assert!(!ran.said.contains("cache keeps"), "{}", ran.said);
    // The wait for the answer can be long, so it is announced.
    assert!(
        ran.said.contains("asking it one test question"),
        "{}",
        ran.said
    );
}

#[test]
fn an_image_that_is_here_is_not_asked_for_again() {
    // A run without network, where only the model had to move.
    let ran = updated(|d| (d.has_new, d.pulls) = (true, false));
    assert_eq!(ran.outcome, Ok(Outcome::Moved));
    assert!(!ran.changes.iter().any(|c| c == PULL), "{:?}", ran.changes);
}

#[test]
fn an_extractor_that_does_not_answer_goes_back_and_loses_nothing() {
    let no_claims = r#"{"choices":[{"message":{"content":"{\"claims\":[]}"}}]}"#;
    let no_json = r#"{"choices":[{"message":{"content":"prod-eu"}}]}"#;
    for answer in ["", "{}", no_claims, no_json] {
        let ran = updated(|d| d.answer = answer);
        assert_eq!(ran.outcome, Ok(Outcome::Kept), "{answer}");
        assert_eq!(ran.changes, [COPY, PULL, UP, ASKED, ASKED, BACK]);
        assert!(
            ran.said.contains("so the old one runs again"),
            "{}",
            ran.said
        );
        assert_eq!(ran.noted, "");
    }
    let ran = updated(|d| d.ready = false);
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.changes.last().unwrap(), BACK);
    assert!(
        ran.said.contains("it is broken, so the old one"),
        "{}",
        ran.said
    );
}

#[test]
fn an_old_extractor_that_does_not_come_back_is_said_and_tried_again() {
    let ran = updated(|d| (d.ready, d.back) = (false, 1));
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert!(
        ran.said.contains("the old one did not start again either"),
        "{}",
        ran.said
    );
    // Its container may be stopped now, and the next run goes on all the same.
    assert_eq!(ran.noted, "replacing");
}

#[test]
fn a_model_of_the_users_own_stays_where_it_is() {
    let own = "1111111111111111111111111111111111111111111111111111111111111111\n";
    for installer in [false, true] {
        let mut docker = Docker::new();
        docker.copy = (10, own);
        let ran = run_in(docker, installer, "");
        assert_eq!(ran.outcome, Ok(Outcome::Kept));
        assert_eq!(ran.changes, [COPY]);
        assert!(!ran.said.contains("WARNING"), "{}", ran.said);
    }
}

#[test]
fn another_model_in_the_settings_is_downloaded_before_ours_goes() {
    let ours = "3d5930dd81308fadd4f461437d353abacce9c161d9e1dbb70d14c54c1e575980\n";
    let ran = updated(|d| d.copy = (10, ours));
    assert_eq!(ran.outcome, Ok(Outcome::Moved));
    assert_eq!(ran.changes[..4], [COPY, FETCH, PULL, UP]);
    // What releases up to 0.12.0 put into the image is ours too.
    let earlier = "69ea042d3d5bc9e45b78d3a2705c6ab54ccfeebaf56bf985becf8599df6cc04d\n";
    let ran = updated(|d| d.copy = (10, earlier));
    assert_eq!(ran.changes[..4], [COPY, FETCH, PULL, UP]);
    let ran = updated(|d| (d.copy, d.fetch) = ((10, ours), 1));
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.changes, [COPY, FETCH]);
}

#[test]
fn a_copy_that_fails_changes_nothing_and_says_why() {
    let small = "extractor model: 7.3 GB of free disk are needed where Docker keeps its volumes, and 3.0 GB are free\n";
    let ran = updated(|d| d.copy = (11, small));
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.changes, [COPY]);
    assert!(
        ran.said.contains("7.3 GB of free disk are needed"),
        "{}",
        ran.said
    );
    let ran = updated(|d| d.copy = (125, "permission denied"));
    assert_eq!(ran.changes, [COPY]);
    let ran = updated(|d| d.pulls = false);
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.changes, [COPY, PULL]);
}

#[test]
fn what_is_not_an_older_releases_extractor_is_left_alone() {
    type Change = fn(&mut Docker);
    let cases: [(&str, Change); 7] = [
        ("no extractor here", |d| d.config = json!({"services": {}})),
        ("compose files of an older release", |d| {
            d.config["services"][SERVICE]["volumes"] = json!([]);
        }),
        ("the user's file", |d| {
            let own =
                json!({"type": "bind", "source": "/m.gguf", "target": "/models/extractor.gguf"});
            d.config["services"][SERVICE]["volumes"]
                .as_array_mut()
                .unwrap()
                .push(own);
        }),
        ("the user's folder", |d| {
            let own = json!({"type": "bind", "source": "/m", "target": "/models"});
            d.config["services"][SERVICE]["volumes"]
                .as_array_mut()
                .unwrap()
                .push(own);
        }),
        ("no old image", |d| d.old = None),
        ("no container", |d| d.running = None),
        ("stopped by the user", |d| d.running = Some(false)),
    ];
    for (name, change) in cases {
        let ran = updated(change);
        assert_eq!(ran.outcome, Ok(Outcome::Current), "{name}");
        assert_eq!(ran.changes, [""; 0], "{name}");
    }
}

#[test]
fn a_move_that_was_cut_short_is_finished() {
    // Killed while the container was replaced: none of them runs.
    let mut docker = Docker::new();
    docker.running = Some(false);
    docker.has_new = true;
    let ran = run_in(docker, false, "replacing");
    assert_eq!(ran.outcome, Ok(Outcome::Moved));
    assert_eq!(ran.noted, "");
    // Killed before the old image went: the new one runs already.
    let ran = updated(|d| d.has_new = true);
    assert_eq!(ran.changes[ran.changes.len() - 2..], GONE);
    // Killed between the old image and the build cache.
    let mut docker = Docker::new();
    docker.old = None;
    docker.cache = Some(json!([record("one", BUILD_STEPS[0], "5.34GB")]));
    let ran = run_in(docker, false, "clearing");
    assert_eq!(ran.changes, ["builder prune -af --filter id=one"]);
    assert_eq!(ran.noted, "");
}

#[test]
fn a_repair_that_cannot_go_on_stays_noted() {
    // None of them may be running, so the next run has to look again.
    let mut docker = Docker::new();
    (docker.running, docker.pulls) = (Some(false), false);
    let ran = run_in(docker, false, "replacing");
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.noted, "replacing");
    // A copy that could not even start changed nothing.
    let ran = updated(|d| d.pulls = false);
    assert_eq!(ran.noted, "");
    // One that the user has stopped since is theirs to start.
    let mut docker = Docker::new();
    docker.running = Some(false);
    let ran = run_in(docker, false, "copying");
    assert_eq!((ran.changes.len(), ran.noted.as_str()), (0, ""));
}

#[test]
fn a_docker_that_does_not_answer_settles_nothing() {
    let old_image = "{{.Id}} pseudolife-extractor:gemma4-e4b";
    for (step, silent) in [
        ("replacing", old_image),
        ("clearing", old_image),
        ("copying", old_image),
        ("copying", "ps -a -q pseudolife-extractor"),
        ("copying", "inspect c1"),
    ] {
        let mut docker = Docker::new();
        docker.silent = Some(silent);
        let ran = run_in(docker, false, step);
        assert_eq!(ran.outcome, Ok(Outcome::Current), "{step} {silent}");
        assert_eq!(ran.changes, [""; 0], "{step} {silent}");
        assert_eq!(ran.noted, step, "{silent}");
        assert!(ran.said.contains("Docker did not say"), "{}", ran.said);
    }
}

#[test]
fn an_extractor_whose_old_image_went_during_the_repair_is_started() {
    let gone = || {
        let mut docker = Docker::new();
        (docker.old, docker.running) = (None, None);
        docker
    };
    let ran = run_in(gone(), false, "replacing");
    assert_eq!(ran.changes, [UP]);
    assert_eq!(ran.noted, "");
    let mut docker = gone();
    docker.silent = Some(" up -d --no-deps --no-build pseudolife-extractor");
    let ran = run_in(docker, false, "replacing");
    assert_eq!(ran.outcome, Ok(Outcome::Kept));
    assert_eq!(ran.noted, "replacing");
}

#[test]
fn after_ctrl_c_the_next_run_goes_on_from_the_same_step() {
    for (during, step) in [
        (" copy", "copying"),
        (" pull ", "copying"),
        (" up -d ", "replacing"),
        ("exec c1", "replacing"),
        ("image rm", "clearing"),
        ("system df", "clearing"),
        ("builder prune", "clearing"),
    ] {
        let ran = updated(|d| {
            d.cache = Some(json!([record("one", BUILD_STEPS[0], "5.34GB")]));
            d.cancel = Some(during);
        });
        assert_eq!(ran.noted, step, "{during}");
        assert!(!ran.said.contains("are gone"), "{during}: {}", ran.said);
    }
    // The rest of the clearing, once the old image has gone.
    let mut docker = Docker::new();
    docker.old = None;
    docker.cache = Some(json!([record("one", BUILD_STEPS[0], "5.34GB")]));
    docker.cancel = Some("builder prune");
    assert_eq!(run_in(docker, false, "clearing").noted, "clearing");
}

#[test]
fn nothing_is_replaced_that_the_next_run_could_not_repair() {
    let docker = Docker::new();
    let data = docker.data.clone();
    // A folder where the note belongs: it cannot be written.
    std::fs::create_dir_all(data.join("extractor-move/in-the-way")).unwrap();
    let docker = Arc::new(Mutex::new(docker));
    let mut update = Update::new(Options {
        as_json: true,
        ..Options::default()
    });
    let answering = docker.clone();
    update.command_script = Some(Box::new(move |args| answering.lock().unwrap().act(args)));
    let outcome = Move {
        compose: &words("-f base.yml"),
        env: &Environment::new(),
        data: &data,
        installer: false,
    }
    .run(&mut update);
    let _ = std::fs::remove_dir_all(&data);
    assert_eq!(outcome, Ok(Outcome::Kept));
    let calls = docker.lock().unwrap().calls.join("\n");
    assert!(
        !calls.contains(" up -d ") && !calls.contains(" copy"),
        "{calls}"
    );
    let said = update.report.steps.join("\n");
    assert!(said.contains("cannot write to"), "{said}");
}

#[test]
fn an_image_that_the_settings_name_is_never_taken_for_the_new_one() {
    // The old image itself, or one of the user's own.
    for image in [OLD_IMAGE, "example.com/mine:1"] {
        for installer in [false, true] {
            let mut docker = Docker::new();
            docker.config["services"][SERVICE]["image"] = json!(image);
            let ran = run_in(docker, installer, "");
            assert_eq!(ran.outcome, Ok(Outcome::Current), "{image}");
            assert_eq!(ran.changes, [""; 0], "{image}");
        }
    }
}

#[test]
fn a_users_build_stays_on_the_image_they_built() {
    let build = |d: &mut Docker| {
        d.config["services"][SERVICE]["build"] = json!({"context": "ops", "args": {"MODEL_URL": "https://example.com/m.gguf", "MODEL_SHA256": "ab"}});
    };
    let ran = updated(build);
    assert_eq!((ran.outcome, ran.changes.len()), (Ok(Outcome::Kept), 0));
    let ran = installed(build);
    assert_eq!((ran.outcome, ran.changes.len()), (Ok(Outcome::Kept), 0));
    // Nothing was built yet, and the release builds none.
    let ran = installed(|d| {
        build(d);
        d.old = None;
    });
    let refusal = ran.outcome.unwrap_err();
    assert!(
        refusal.contains("as PSEUDOLIFE_EXTRACTOR_MODEL_URL"),
        "{refusal}"
    );
    // The address can hold a key.
    assert!(!refusal.contains("example.com"), "{refusal}");
    assert_eq!(ran.changes.len(), 0);
}

#[test]
fn a_build_that_works_but_names_no_image_is_told_to_name_it() {
    let ran = installed(|d| {
        d.config["services"][SERVICE]["build"] =
            json!({"dockerfile_inline": "FROM scratch", "context": "/x"});
        d.old = None;
    });
    let refusal = ran.outcome.unwrap_err();
    assert!(refusal.contains("image: my-extractor:1"), "{refusal}");
    assert!(!refusal.contains("MODEL_URL"), "{refusal}");
}

#[test]
fn an_image_that_the_user_builds_under_their_own_name_stays_in_use() {
    let folder = crate::cli::update::seams::temp_root().join(format!(
        "pseudolife-recipe-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("Mine"), "FROM scratch\n").unwrap();
    let build = |recipe: &str, here: bool, old: bool| {
        let build = json!({"context": &folder, "dockerfile": recipe});
        installed(|d| {
            let service = &mut d.config["services"][SERVICE];
            (service["build"], service["image"]) = (build, json!("mine:1"));
            d.has_new = here;
            d.old = d.old.filter(|_| old);
        })
    };
    for old in [false, true] {
        // The recipe of older releases, which Compose no longer finds.
        let ran = build("Dockerfile", true, old);
        assert_eq!(ran.outcome, Ok(Outcome::KeptBuild));
        assert_eq!(ran.changes.len(), 0);
        assert!(build("Dockerfile", false, old).outcome.is_err());
        // A recipe of their own works as ever.
        for here in [false, true] {
            assert_eq!(build("Mine", here, old).outcome, Ok(Outcome::Current));
        }
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_first_install_downloads_the_model_and_goes_on_without_it() {
    for (fetch, pulls) in [(0, true), (1, true), (0, false)] {
        let ran = installed(|d| (d.old, d.running, d.fetch, d.pulls) = (None, None, fetch, pulls));
        assert_eq!(ran.outcome, Ok(Outcome::Current));
        assert_eq!(
            ran.changes,
            if pulls { vec![PULL, FETCH] } else { vec![PULL] }
        );
    }
    // The installers start the stack next, so a container is not needed.
    let ran = installed(|d| d.running = Some(false));
    assert_eq!(ran.outcome, Ok(Outcome::Moved));
}

#[test]
fn only_our_own_copies_leave_the_build_cache() {
    let folded = BUILD_STEPS[0]
        .replace(" && ", "     && ")
        .replace(" || ", "          || ");
    let other = "mount / from exec /bin/sh -c curl -fSL https://example.com/extractor.gguf -o /models/extractor.gguf";
    // One download and one layer; the containerd store keeps them packed too.
    let ran = updated(|d| {
        d.cache = Some(json!([
            record("one", &folded, "5.34GB"),
            record("copied", BUILD_STEPS[3], "10.67GB"),
            // The user's own model, built with our file: the same text.
            record("lighter", BUILD_STEPS[0], "2.44GB"),
            record("theirs", other, "5.34GB"),
            record("", BUILD_STEPS[0], "5.34GB"),
        ]));
    });
    let pruned: Vec<_> = ran
        .changes
        .iter()
        .filter(|c| c.starts_with("builder"))
        .collect();
    let by_id = |id: &str| format!("builder prune -af --filter id={id}");
    assert_eq!(pruned, [&by_id("one"), &by_id("copied")]);
    assert!(ran.said.contains("keeps 2.44GB"), "{}", ran.said);
    assert!(ran.said.contains("--filter id=lighter"), "{}", ran.said);
    assert!(!ran.said.contains("theirs"), "{}", ran.said);
}

#[test]
fn copies_that_may_be_the_users_are_named_and_left() {
    // One of two can be a model of the user's own, built with our file, and
    // so can a single one from before 0.27.0.
    for steps in [&[1, 1, 3][..], &[0, 1], &[3, 3], &[2], &[2, 3], &[0, 2]] {
        let ran = updated(|d| {
            d.cache = Some(
                steps
                    .iter()
                    .enumerate()
                    .map(|(n, step)| record(&format!("r{n}"), BUILD_STEPS[*step], "5.34GB"))
                    .collect(),
            );
        });
        assert!(
            !ran.changes.iter().any(|c| c.starts_with("builder")),
            "{steps:?}: {:?}",
            ran.changes
        );
        for n in 0..steps.len() {
            assert!(ran.said.contains(&format!("--filter id=r{n}")), "{steps:?}");
        }
        assert!(!ran.said.contains("cache are gone"), "{}", ran.said);
    }
}

#[test]
fn a_cache_that_docker_does_not_name_clearly_is_left() {
    type Change = fn(&mut Docker);
    let cases: [Change; 4] = [
        |d| d.version = "20.10.24",
        |d| d.version = "",
        |d| d.cache = None,
        |d| d.cache = Some(json!("a table")),
    ];
    for change in cases {
        let ran = updated(|d| {
            d.cache = Some(json!([record("one", BUILD_STEPS[0], "5.34GB")]));
            change(d);
        });
        assert_eq!(ran.outcome, Ok(Outcome::Moved));
        assert!(
            !ran.changes.iter().any(|c| c.starts_with("builder")),
            "{:?}",
            ran.changes
        );
        assert!(ran.said.contains("docker builder prune"), "{}", ran.said);
    }
}

/// The texts above are what a build of the released file leaves, and the
/// overlay is the one that the installers use.
#[test]
fn the_texts_match_the_files_in_ops() {
    let ops = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ops");
    let read = |name: &str| {
        std::fs::read_to_string(ops.join(name))
            .unwrap()
            .replace("\r\n", "\n")
    };
    let recipe = read("Dockerfile.extractor").replace("\\\n", " ");
    let run = recipe
        .lines()
        .find_map(|line| line.strip_prefix("RUN "))
        .unwrap();
    let run = run.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        format!("mount / from exec /bin/sh -c {run}"),
        BUILD_STEPS[0]
    );
    assert!(recipe.contains(&format!("ARG MODEL_SHA256={}\n", RELEASED[0])));
    let overlay = read("docker-compose.keep-extractor.yml");
    let overlay: String = overlay
        .split_inclusive('\n')
        .filter(|l| !l.starts_with('#'))
        .collect();
    assert_eq!(overlay, KEEP);
    let other = read("docker-compose.keep-extractor-build.yml");
    assert!(other.ends_with("\n  pseudolife-extractor:\n    build: !reset null\n"));
    let base = read("docker-compose.yml");
    assert!(
        base.contains(&format!(":-{}}}", RELEASED[0])) && base.contains(&format!(":{STORE}\n"))
    );
}
