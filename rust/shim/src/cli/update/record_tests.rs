//! The record of an update's run and the way back in it, written against a
//! Docker that says only which engine it is (issue #2962).
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Host {
    data: PathBuf,
    asked: Arc<AtomicUsize>,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.data);
    }
}
impl Host {
    fn new() -> Self {
        let data = seams::temp_root().join(format!("pl-record-{}", new_id()));
        fs::create_dir_all(&data).unwrap();
        Self {
            data,
            asked: Arc::default(),
        }
    }
    fn on(&self, engine: &'static str) -> Update {
        let mut update = Update::new(Options::parse(vec![]).unwrap());
        update.o.as_json = true;
        update.docker = "scripted-docker".into();
        update.data_override = Some(self.data.clone());
        let asked = self.asked.clone();
        update.command_script = Some(Box::new(move |args| {
            assert_eq!(args[0], "info", "a record may not run docker {args:?}");
            asked.fetch_add(1, Ordering::SeqCst);
            if engine.is_empty() {
                (1, "forbidden".into())
            } else {
                (0, format!("{engine}\n"))
            }
        }));
        update
    }
    /// A run that holds the lock and has begun.
    fn run(&self) -> Update {
        let mut update = self.on("ENGINE:A");
        update.lock = Some(update.own_lock().unwrap());
        update.record_begin();
        update
    }
    fn files(&self, prefix: &str) -> Vec<PathBuf> {
        interrupted::files(&self.data.join("update-engine"), prefix)
    }
    fn path(&self) -> PathBuf {
        let found = self.files(PREFIX);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].clone()
    }
    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.path()).unwrap()).unwrap()
    }
    fn text(&self) -> String {
        fs::read_to_string(&self.files(TEXT_PREFIX)[0]).unwrap()
    }
    /// A whole update from `from` to `to` that moved the schema.
    fn updated(&self, from: &str, to: &str) {
        let mut update = self.run();
        update.record_back(self.back(from, to));
        update.record_replacing(None);
        update.record_step(step::CHECK);
        update.record_accepted(&json!({"schema": 60}));
        update.record_step(step::APPS);
        update.record_done(0);
    }
    fn back(&self, from: &str, to: &str) -> Back {
        Back {
            from: Some(from.into()),
            to: to.into(),
            commands: vec![
                "      unset PSEUDOLIFE_IMAGE_TAG".into(),
                format!("      docker compose BACK-TO-{from}"),
            ],
            complete: false,
            backup: json!({"dump": self.data.join("dump.sql.gz"), "state_archive": null}),
            bank: Some(String::new()),
            schema_before: Some(59),
            schema: Some(60),
        }
    }
}

fn names(record: &Value) -> Vec<&str> {
    let steps = record["run"]["steps"].as_array().unwrap();
    steps.iter().map(|s| s["name"].as_str().unwrap()).collect()
}

#[test]
fn an_update_writes_its_steps_its_end_and_a_way_back_that_a_shell_takes() {
    let host = Host::new();
    let mut update = host.run();
    let record = host.record();
    assert_eq!(record["format"], 1);
    assert!(record["seq"].as_i64().unwrap() >= now() - 5);
    assert_eq!(record["run"]["server"], "unchanged");
    assert_eq!(record["run"]["started_by"], "command");
    assert_eq!(record["run"]["ended_at"], Value::Null);
    assert_eq!(record["way_back"], Value::Null);

    update.record_step(step::BACKUP);
    update.record_backup(&json!({"dump": host.data.join("dump.sql.gz")}));
    update.record_back(host.back("9.9.8", "9.9.9"));
    update.record_replacing(None);
    let record = host.record();
    assert_eq!(record["run"]["server"], "replacing");
    assert_eq!(record["run"]["backup"]["file"], "dump.sql.gz");
    assert_eq!(record["way_back"]["from"], "9.9.8");
    assert_eq!(record["way_back"]["schema_moved"], true);

    update.record_step(step::CHECK);
    update.record_accepted(&json!({"schema": 60}));
    update.record_done(0);
    let record = host.record();
    assert_eq!(names(&record), ["prepare", "backup", "server", "check"]);
    assert_eq!(record["run"]["server"], "accepted");
    assert_eq!(record["run"]["outcome"], "updated");
    assert_eq!(record["run"]["exit_code"], 0);
    assert!(record["run"]["ended_at"].is_i64());

    // The server's commands first, then the bank.
    let text = host.text();
    let lines: Vec<_> = text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(
        lines[..2],
        ["unset PSEUDOLIFE_IMAGE_TAG", "docker compose BACK-TO-9.9.8"]
    );
    assert!(lines[2].starts_with("pseudolife-mcp restore --backup-file "));
    assert!(lines[2].starts_with("pseudolife-mcp restore ") && !lines[2].contains("--yes"));
    assert_eq!(lines.len(), 3, "{text}");
    assert!(text.starts_with("# The way back from release 9.9.9 to 9.9.8 "));
}

#[test]
fn the_way_back_outlives_the_runs_that_replace_nothing() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let (before, text) = (host.record(), host.text());

    let mut nothing_to_do = host.run();
    nothing_to_do.record_done(3);
    drop(nothing_to_do);
    let after = host.record();
    assert_eq!(after["run"]["outcome"], "current");
    assert_ne!(after["run"]["id"], before["run"]["id"]);
    assert_ne!(after["seq"], before["seq"]);

    let mut refused = host.run();
    refused.record_failed(&UpdateError::usage("no. Nothing was changed"));
    drop(refused);
    let after = host.record();
    assert_eq!(after["run"]["outcome"], "refused");
    assert_eq!(after["run"]["message"], "no. Nothing was changed");
    assert_eq!(after["way_back"], before["way_back"]);
    assert_eq!(host.text(), text);
}

#[test]
fn a_replacement_of_postgresql_alone_changes_only_its_own_line() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let before = host.record();
    let mut update = host.run();
    update.report.current = Some("9.9.9".into());
    update.report.target = Some("9.9.9".into());
    update.record_replacing(Some("docker compose BACK-POSTGRES"));
    update.record_accepted(&Value::Null);
    update.record_done(0);
    let after = host.record();
    assert_eq!(after["run"]["outcome"], "updated");
    assert_eq!(after["way_back"]["lines"], before["way_back"]["lines"]);
    assert_eq!(after["way_back"]["from"], "9.9.8");
    assert_eq!(
        after["way_back"]["postgres"],
        json!(["docker compose BACK-POSTGRES"])
    );
    assert!(host.text().contains("\ndocker compose BACK-POSTGRES\n"));
}

#[test]
fn a_run_that_ends_in_postgresqls_step_leaves_the_servers_way_back() {
    for (state, server, postgres) in [
        ("restored", "restored", json!([])),
        (
            "recreated",
            "accepted",
            json!(["docker compose BACK-POSTGRES"]),
        ),
        (
            "restore_failed",
            "replacing",
            json!(["docker compose BACK-POSTGRES"]),
        ),
    ] {
        let host = Host::new();
        host.updated("9.9.8", "9.9.9");
        let before = host.record();
        let mut update = host.run();
        update.record_back(host.back("9.9.9", "9.9.10"));
        update.record_replacing(Some("docker compose BACK-POSTGRES"));
        update.report.postgres = Some(json!({"state": state}));
        update.record_failed(&UpdateError::new("PostgreSQL did not start"));
        let after = host.record();
        assert_eq!(after["run"]["server"], server, "{state}");
        assert_eq!(after["run"]["outcome"], "failed", "{state}");
        assert_eq!(after["way_back"]["lines"], before["way_back"]["lines"]);
        assert_eq!(after["way_back"]["to"], "9.9.9", "{state}");
        assert_eq!(after["way_back"]["postgres"], postgres, "{state}");
    }
}

#[test]
fn a_new_server_that_fails_its_check_keeps_the_way_back_from_before_it_too() {
    let host = Host::new();
    host.updated("9.9.7", "9.9.8");
    host.updated("9.9.8", "9.9.9");
    let before = host.record();
    // Only the newest one is kept once its server passed its check.
    assert_eq!(before["way_back"]["from"], "9.9.8");
    assert!(before["way_back"]["earlier"].is_null());
    let mut update = host.run();
    update.record_back(host.back("9.9.9", "9.9.10"));
    update.record_replacing(None);
    update.record_step(step::CHECK);
    update.record_failed(&UpdateError::new("the daemon failed its health gate"));
    let after = host.record();
    assert_eq!(after["run"]["server"], "replacing");
    assert_eq!(after["run"]["outcome"], "failed");
    assert_eq!(after["way_back"]["from"], "9.9.9");
    assert_eq!(after["way_back"]["earlier"], before["way_back"]);
}

#[test]
fn the_restore_is_a_line_to_run_only_when_the_bank_needs_it() {
    let host = Host::new();
    let runs = |back: &Back| {
        back.lines()
            .iter()
            .filter(|line| !line.starts_with('#'))
            .any(|line| line.contains("restore"))
    };
    let mut back = host.back("9.9.8", "9.9.9");
    assert!(runs(&back));
    back.schema = Some(59);
    assert!(!runs(&back));
    assert!(back.lines().join("\n").contains("needs no restore"));
    // Nobody knows: the line stands there with its condition.
    back.schema = None;
    assert!(runs(&back));
    assert!(back.lines().join("\n").contains("only if the older server"));
    back.schema = Some(60);
    back.backup = json!({});
    assert!(!runs(&back));
    assert!(back.lines().join("\n").contains("took no backup"));
    assert!(!back.lines().join("\n").contains("--yes"));
    // An import's commands hold the restore themselves.
    back.complete = true;
    assert_eq!(back.lines(), shell_lines(&back.commands));
}

#[test]
fn the_restore_asks_first_and_goes_to_the_bank_that_was_backed_up() {
    let host = Host::new();
    let mut back = host.back("9.9.8", "9.9.9");
    let restore = |back: &Back| {
        let lines = back.lines();
        let at = lines
            .iter()
            .position(|l| l.contains("restore --backup-file"));
        let at = at.unwrap();
        // Lines that are pasted together do not reach it after a failure: it
        // asks, and what follows it is no yes.
        assert!(lines[at - 1].contains("only after every line above worked"));
        assert!(!lines[at].contains("--yes"), "{lines:?}");
        assert!(lines[at + 1].starts_with("# "), "{lines:?}");
        lines[at].clone()
    };
    let plain = restore(&back);
    assert!(plain.starts_with("pseudolife-mcp restore "), "{plain}");
    assert!(!plain.contains("container"), "{plain}");
    let named = |name: &str| json!({"Name": name});
    let own = (
        named("/pseudolife-mcp-postgres"),
        named("/pseudolife-mcp-daemon"),
    );
    assert_eq!(bank_options(&own.0, &own.1).as_deref(), Some(""));
    back.bank = bank_options(&named("/mine-pg-1"), &named("/mine-daemon-1"));
    let quote = seams::quote;
    assert_eq!(
        restore(&back),
        format!(
            "{plain} --container {} --daemon-container {}",
            quote("mine-pg-1"),
            quote("mine-daemon-1")
        )
    );
    // Not knowing which bank it was is no reason to offer another one.
    back.bank = bank_options(&json!({}), &own.1);
    assert_eq!(back.bank, None);
    assert!(restore(&back).starts_with("# pseudolife-mcp restore "));
}

#[test]
fn a_text_of_another_way_back_is_never_named() {
    let host = Host::new();
    host.updated("9.9.7", "9.9.8");
    let old = host.text();
    host.updated("9.9.8", "9.9.9");
    let path = host.files(TEXT_PREFIX)[0].clone();
    let line = || host.on("ENGINE:A").way_back_line(Some("9.9.9"));
    assert!(line().is_some());
    // The text could not be replaced, or the run was cut off before the
    // record followed it.
    fs::write(&path, &old).unwrap();
    assert_eq!(line(), None);
    // PostgreSQL's own line belongs to it too.
    let record = host.record();
    let mut other = record.clone();
    other["way_back"]["postgres"] = json!(["docker compose PG"]);
    host.run().record_done(3);
    assert!(line().is_some(), "the next run repairs it");
    fs::write(host.path(), other.to_string()).unwrap();
    assert_eq!(line(), None);
}

#[cfg(unix)]
#[test]
fn a_text_with_other_access_rights_is_written_anew() {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::new();
    host.updated("9.9.7", "9.9.8");
    let path = host.files(TEXT_PREFIX)[0].clone();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    host.updated("9.9.8", "9.9.9");
    assert!(host.text().contains("BACK-TO-9.9.8"));
    let line = host.on("ENGINE:A").way_back_line(Some("9.9.9"));
    assert!(line.is_some());
}

#[test]
fn a_scheduled_run_that_holds_off_leaves_the_record_as_it_is() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let mut failed = host.run();
    failed.record_failed(&UpdateError::new("the image could not be pulled"));
    drop(failed);
    let before = fs::read(host.path()).unwrap();
    let scheduled = || {
        let mut update = host.on("ENGINE:A");
        update.o.unattended = true;
        update.lock = Some(update.own_lock().unwrap());
        update.record_begin();
        update.record_step(step::BACKUP);
        update.record_back(host.back("9.9.9", "9.9.10"));
        update
    };
    let held = UpdateError {
        message:
            "held off after the backup because 1 session(s) became active: W1 on box.example.com"
                .into(),
        exit_code: unattended::HELD_OFF,
        attended_required: false,
    };
    let mut update = scheduled();
    assert_eq!(
        fs::read(host.path()).unwrap(),
        before,
        "it may still hold off"
    );
    update.record_failed(&held);
    update.record_done(unattended::HELD_OFF);
    assert_eq!(fs::read(host.path()).unwrap(), before);
    drop(update);
    let mut update = scheduled();
    update.record_done(3);
    assert_eq!(fs::read(host.path()).unwrap(), before);
    drop(update);

    // Every other end is written, with the steps that led to it.
    let mut update = scheduled();
    update.record_failed(&UpdateError::new("the backup failed"));
    let record = host.record();
    assert_eq!(record["run"]["started_by"], "schedule");
    assert_eq!(names(&record), ["prepare", "backup"]);
    assert_eq!(record["run"]["message"], "the backup failed");
    assert_eq!(record["way_back"]["to"], "9.9.9");
    drop(update);

    // Once a container is replaced it is no longer a run that did nothing.
    // Its message names no session.
    let mut update = scheduled();
    update.record_replacing(Some("docker compose PG"));
    assert_eq!(host.record()["run"]["server"], "replacing");
    update.record_failed(&held);
    let record = host.record();
    assert_eq!(record["run"]["outcome"], "needs_person");
    let message = record["run"]["message"].as_str().unwrap();
    assert!(message.starts_with("held off: "), "{message}");
    assert!(
        !message.contains("W1") && !message.contains("box"),
        "{message}"
    );
}

#[test]
fn a_scheduled_updater_that_died_is_written_down_by_the_one_that_started_it() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let before = fs::read(host.path()).unwrap();
    let mut parent = host.on("ENGINE:A");
    parent.o.unattended = true;
    parent.lock = Some(parent.own_lock().unwrap());
    let id = new_id();
    for code in [0, 3, 4] {
        parent.record_close(&id, code, "9.9.10");
        assert_eq!(fs::read(host.path()).unwrap(), before, "{code}");
    }
    parent.record_close(&id, 137, "9.9.10");
    let record = host.record();
    assert_eq!(record["run"]["id"], *id);
    assert_eq!(record["run"]["outcome"], "failed");
    assert_eq!(record["run"]["exit_code"], 137);
    assert_eq!(record["way_back"]["to"], "9.9.9");
}

#[test]
fn a_line_that_is_no_command_becomes_a_comment() {
    let printed = [
        "      After restoring the original image, restore the bank:",
        "docker tag <surviving-rollback-tag> image",
        "  PSEUDOLIFE_IMAGE_TAG='9.9.9' docker compose up",
        "",
        "$env:A='b'; docker compose up",
    ]
    .map(String::from);
    assert_eq!(
        shell_lines(&printed),
        [
            "# After restoring the original image, restore the bank:",
            "# docker tag <surviving-rollback-tag> image",
            "PSEUDOLIFE_IMAGE_TAG='9.9.9' docker compose up",
            "$env:A='b'; docker compose up",
        ]
    );
}

#[test]
fn nothing_can_add_a_line_of_its_own_to_the_commands() {
    let host = Host::new();
    // A server's answer and a printed line, as no release writes them.
    host.updated("9.9.8\ntouch added", "9.9.9+build.1");
    let mut update = host.run();
    let mut back = host.back("9.9.9+build.1", "9.9.10\rtouch added");
    back.commands.push("docker ps\ntouch added".into());
    update.record_back(back);
    update.record_replacing(None);
    let record = host.record();
    assert_eq!(record["way_back"]["from"], "9.9.9+build.1");
    assert!(record["way_back"]["to"].is_null());
    assert!(record["way_back"]["earlier"]["from"].is_null());
    assert!(record["run"]["to"].is_null());
    let text = host.text();
    assert!(text.contains("# docker ps touch added\n"), "{text}");
    assert!(!text.contains('\r'), "{text}");
    assert!(
        text.lines().all(|line| !line.starts_with("touch")),
        "{text}"
    );
}

#[test]
fn a_record_that_cannot_be_written_costs_one_line() {
    let host = Host::new();
    host.run().record_done(3);
    let path = host.path();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let mut update = host.run();
    update.record_back(host.back("9.9.8", "9.9.9"));
    update.record_replacing(None);
    update.record_accepted(&Value::Null);
    update.record_done(0);
    assert!(path.is_dir());
    let steps = &update.report.steps;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].contains("could not write down in"), "{steps:?}");
    assert!(steps[0].ends_with("; the update goes on"), "{steps:?}");
}

#[test]
fn a_record_of_another_release_is_read_as_far_as_it_is_known() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let path = host.path();
    let write_back = |value: &Value| {
        seams::write_atomic(&path, &serde_json::to_vec(value).unwrap()).unwrap();
    };
    // Fields and values that this release does not know.
    let mut newer = host.record();
    newer["another"] = json!({"a": 1});
    newer["run"]["outcome"] = json!("something_new");
    newer["run"]["another"] = json!([1]);
    newer["way_back"]["another"] = json!("kept");
    write_back(&newer);
    host.run().record_done(3);
    let after = host.record();
    assert_eq!(after["way_back"], newer["way_back"]);
    assert_eq!(
        after["run"].get("another"),
        None,
        "that was the other run's"
    );

    // A part that cannot be read does not take the other with it.
    let mut odd = host.record();
    odd["run"] = json!("?");
    write_back(&odd);
    host.run().record_done(3);
    assert_eq!(host.record()["way_back"], odd["way_back"]);

    // Another format is not read, and neither is half a file.
    let whole = serde_json::to_vec(&host.record()).unwrap();
    let mut other = host.record();
    other["format"] = json!(2);
    for bytes in [
        serde_json::to_vec(&other).unwrap(),
        whole[..whole.len() / 2].to_vec(),
        vec![],
    ] {
        seams::write_atomic(&path, &bytes).unwrap();
        assert_eq!(host.on("ENGINE:A").way_back_line(None), None);
        let mut update = host.run();
        update.record_done(3);
        assert!(update.report.steps.is_empty(), "{:?}", update.report.steps);
        let record = host.record();
        assert_eq!(record["format"], 1);
        assert_eq!(record["way_back"], Value::Null);
        assert!(record["seq"].as_i64().unwrap() >= now() - 60);
    }
}

#[test]
fn two_engines_keep_two_records_and_an_unnamed_one_keeps_none() {
    let host = Host::new();
    host.updated("9.9.8", "9.9.9");
    let first = fs::read(host.path()).unwrap();
    let path = host.path();
    let mut other = host.on("ENGINE:B");
    other.record_begin();
    other.record_done(3);
    assert_eq!(host.files(PREFIX).len(), 2);
    assert_eq!(fs::read(&path).unwrap(), first);
    assert_eq!(other.way_back_line(Some("9.9.9")), None);

    let mut unnamed = host.on("");
    unnamed.record_begin();
    unnamed.record_step(step::BACKUP);
    unnamed.record_done(0);
    assert_eq!(host.files(PREFIX).len(), 2);
    assert!(unnamed.report.steps.is_empty());
}

#[test]
fn the_way_back_is_named_while_its_release_runs() {
    let host = Host::new();
    assert_eq!(host.on("ENGINE:A").way_back_line(None), None);
    assert_eq!(
        host.asked.load(Ordering::SeqCst),
        0,
        "no record, no question"
    );
    host.updated("9.9.8", "9.9.9");
    let line = host.on("ENGINE:A").way_back_line(Some("9.9.9")).unwrap();
    assert!(line.contains("release 9.9.8 back"), "{line}");
    let text = host.files(TEXT_PREFIX)[0].clone();
    assert!(line.ends_with(&*text.to_string_lossy()), "{line}");
    // The server does not answer: that is when somebody looks for it.
    assert!(host.on("ENGINE:A").way_back_line(None).is_some());
    // Somebody went back already.
    assert_eq!(host.on("ENGINE:A").way_back_line(Some("9.9.8")), None);
    fs::remove_file(text).unwrap();
    assert_eq!(host.on("ENGINE:A").way_back_line(Some("9.9.9")), None);
    // The next run that writes its record writes the copy again.
    host.run().record_done(3);
    assert!(host.on("ENGINE:A").way_back_line(Some("9.9.9")).is_some());
}

#[test]
fn an_updater_that_another_one_started_goes_on_with_its_record() {
    let host = Host::new();
    let mut parent = host.run();
    let id = parent.record_id().unwrap().to_owned();
    assert!(is_id(&id));
    let child = |run: Option<&str>| {
        let mut child = host.on("ENGINE:A");
        child.o.handoff.from = Some(std::process::id().to_string());
        child.o.handoff.run = run.map(str::to_owned);
        child.lock = Some(child.own_lock().unwrap());
        child.record_begin();
        child
    };
    let mut first = child(Some(&id));
    assert_eq!(host.record()["run"]["id"], *id);
    first.record_step(step::BACKUP);
    first.record_done(0);
    let ended = host.record();
    assert_eq!(names(&ended), ["prepare", "backup"]);
    // It closed its record, so nothing is left to the parent.
    parent.record_close(&id, 0, "9.9.9");
    assert_eq!(host.record(), ended);
    drop((first, parent));

    // A child that died.
    let mut parent = host.run();
    let id = parent.record_id().unwrap().to_owned();
    child(Some(&id)).record_step(step::BACKUP);
    parent.record_close(&id, 137, "9.9.9");
    let record = host.record();
    assert_eq!(record["run"]["outcome"], "failed");
    assert_eq!(record["run"]["exit_code"], 137);
    assert!(
        record["run"]["message"]
            .as_str()
            .unwrap()
            .contains("release 9.9.9's updater ended with exit 137")
    );
    drop(parent);

    // A child whose parent knows of no record begins its own, and the end
    // of another run's updater is not written into it.
    let mut alone = child(None);
    let own = alone.record_id().unwrap().to_owned();
    assert_ne!(own, id);
    host.on("ENGINE:A").record_close(&id, 1, "9.9.9");
    assert_eq!(host.record()["run"]["ended_at"], Value::Null);
    alone.record_done(0);
    assert_eq!(host.record()["run"]["id"], *own);
}

#[test]
fn the_apps_step_handed_on_writes_no_record_of_its_own() {
    let host = Host::new();
    let mut apps = host.on("ENGINE:A");
    apps.o.clients_only = true;
    apps.o.handoff.from = Some("1".into());
    apps.record_begin();
    apps.record_done(0);
    assert!(host.files(PREFIX).is_empty());
}

#[test]
fn a_run_without_the_lock_leaves_another_runs_record_alone() {
    let host = Host::new();
    let mut late = host.run();
    late.lock = None;
    let mut next = host.run();
    let record = host.record();
    late.record_failed(&UpdateError::new("late"));
    assert_eq!(host.record(), record, "the lock was busy");
    next.record_done(3);
    next.lock = None;
    let record = host.record();
    late.record_failed(&UpdateError::new("late"));
    assert_eq!(host.record(), record, "the record is the next run's");
}

#[test]
fn what_is_shown_to_people_holds_no_folder_address_or_secret() {
    let (home, data, other) = if cfg!(windows) {
        (r"C:\Home\A B", r"C:\Home\A B\data", r"D:\x\y.json")
    } else {
        ("/home/a b", "/home/a b/data", "/srv/x/y.json")
    };
    let places = [PathBuf::from(data), PathBuf::from(home)];
    for (said, shown) in [
        (
            "cannot read {data}/f.json; retry",
            "cannot read f.json; retry",
        ),
        ("see ({other}).", "see (y.json)."),
        ("run with --env-file={other}", "run with y.json"),
        ("postgres://u:p@h:5432/db refused", "(address) refused"),
        ("asked http://192.0.2.1:8765/health", "asked (address)"),
        ("no answer from 192.0.2.1.", "no answer from (address)."),
        ("no answer from 192.0.2.1:8765", "no answer from (address)"),
        (
            "no answer from [2001:db8::1]:8765",
            "no answer from (address)",
        ),
        ("no answer from 2001:db8::1", "no answer from (address)"),
        (
            "no answer from db.example.com:5432",
            "no answer from (address)",
        ),
        (
            "release 9.9.9 at 12:30 exit: 4",
            "release 9.9.9 at 12:30 exit: 4",
        ),
        (
            "see https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues",
            "see https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues",
        ),
        ("PGPASSWORD=abc was set", "(hidden) was set"),
        (
            "the schema is 60/61 and/or newer",
            "the schema is 60/61 and/or newer",
        ),
        (
            "run pseudolife-mcp update again",
            "run pseudolife-mcp update again",
        ),
    ] {
        let said = said.replace("{data}", data).replace("{other}", other);
        assert_eq!(public(&said, &places, MESSAGE_LIMIT), shown, "{said}");
    }
    assert_eq!(
        public(&"ä".repeat(600), &[], MESSAGE_LIMIT).chars().count(),
        500
    );
}

#[test]
fn what_a_program_said_is_written_down_in_plain_words_only() {
    let host = Host::new();
    let mut update = host.run();
    let said = "connection refused by db.example.com with key abc123";
    update.quoted.replace(Some(said.into()));
    let error = UpdateError::new(format!("the check failed: {said}; nothing was deployed"));
    update.record_failed(&error);
    let message = host.record()["run"]["message"].as_str().unwrap().to_owned();
    assert_eq!(
        message,
        "the check failed: connection refused by ...; nothing was deployed"
    );
}

#[test]
fn an_end_is_named_by_what_it_left() {
    let run = |step: &str, server: &str| Run {
        step: step.into(),
        server: server.into(),
        ..Run::default()
    };
    for (code, attended, run, expected) in [
        (
            0,
            false,
            run(step::APPS, server::ACCEPTED),
            outcome::UPDATED,
        ),
        (
            3,
            false,
            run(step::PREPARE, server::UNCHANGED),
            outcome::CURRENT,
        ),
        // It only finished what an interrupted one left.
        (
            3,
            false,
            run(step::PREPARE, server::ACCEPTED),
            outcome::UPDATED,
        ),
        (
            2,
            false,
            run(step::BACKUP, server::UNCHANGED),
            outcome::REFUSED,
        ),
        (
            4,
            false,
            run(step::BACKUP, server::UNCHANGED),
            outcome::REFUSED,
        ),
        (
            4,
            true,
            run(step::PREPARE, server::UNCHANGED),
            outcome::NEEDS_PERSON,
        ),
        (
            1,
            false,
            run(step::BACKUP, server::UNCHANGED),
            outcome::FAILED,
        ),
        (
            1,
            false,
            run(step::CHECK, server::REPLACING),
            outcome::FAILED,
        ),
        (
            130,
            false,
            run(step::SERVER, server::REPLACING),
            outcome::FAILED,
        ),
        (
            5,
            false,
            run(step::APPS, server::ACCEPTED),
            outcome::APPS_FAILED,
        ),
        (
            1,
            false,
            run(step::APPS, server::ACCEPTED),
            outcome::APPS_FAILED,
        ),
        // The guard kept the apps where they are, after the server was done.
        (
            2,
            false,
            run(step::CHECK, server::ACCEPTED),
            outcome::APPS_FAILED,
        ),
    ] {
        assert_eq!(outcome_of(code, attended, &run), expected, "{code} {run:?}");
    }
}

const KILL_DATA: &str = "PSEUDOLIFE_UNIT_TEST_RECORD_DATA";

/// Runs only as the process that the test below stops.
#[test]
fn a_run_that_the_record_table_stops() {
    let Some(data) = std::env::var_os(KILL_DATA) else {
        return;
    };
    let host = std::mem::ManuallyDrop::new(Host {
        data: data.into(),
        asked: Arc::default(),
    });
    host.updated("9.9.9", "9.9.10");
}

#[test]
fn a_run_killed_after_any_write_leaves_a_record_that_says_how_far_it_came() {
    let mut servers = vec![];
    for stop in 1.. {
        let host = Host::new();
        host.updated("9.9.8", "9.9.9");
        let before = host.record();
        let code = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::update::record::tests::a_run_that_the_record_table_stops",
            ])
            .env(KILL_DATA, &host.data)
            .env(crate::fault::STOP_AT, stop.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .code();
        let cut = host.record();
        if code == Some(0) {
            assert_eq!(cut["run"]["outcome"], "updated");
            break;
        }
        assert_eq!(code, Some(crate::fault::STOPPED), "stop {stop}");
        let server = cut["run"]["server"].as_str().unwrap().to_owned();
        if cut["run"]["id"] != before["run"]["id"] && cut["run"]["outcome"] != "updated" {
            assert_eq!(cut["run"]["ended_at"], Value::Null, "stop {stop}");
            // Before the server is touched the earlier way back still holds.
            let to = if server == "unchanged" {
                "9.9.9"
            } else {
                "9.9.10"
            };
            assert_eq!(cut["way_back"]["to"], to, "stop {stop}");
            servers.push(server);
        }
        // The next run reads it, and the copy for people is right again.
        host.run().record_done(3);
        let next = host.record();
        assert_eq!(next["way_back"], cut["way_back"], "stop {stop}");
        let to = next["way_back"]["to"].as_str().unwrap();
        assert!(host.text().contains(&format!("from release {to} to ")));
    }
    servers.dedup();
    assert_eq!(servers, ["unchanged", "replacing", "accepted"]);
}
