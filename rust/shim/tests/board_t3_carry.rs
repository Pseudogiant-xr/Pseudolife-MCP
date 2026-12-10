//! The executor's side of a T3 claim (docs/specs/2026-12-09-board-wake-across-hosts.md
//! §4.4, §4.10): only a declared executor asks for claims, a claim leaves the
//! reply before anything reads it, the local binding must match the claim
//! exactly before any fence, the CLI starts only after a fence answered
//! `launch: true` and inside the launch window, and the final report carries
//! the CLI's answer. Thread and environment ids are synthetic placeholders.
//!
//! Real-spawn test in this file (it starts a process and waits on it, so a
//! change to how it does so needs the hosted windows-latest stress loop):
//! `a_fenced_claim_runs_the_cli_and_reports_sent_with_its_run_id`.
mod board_fixture;
use board_fixture::*;
use pseudolife_stdio::board::adapter::Adapter;
use pseudolife_stdio::board::host::{self, Detected};
use pseudolife_stdio::board::t3_exec::Executor;
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const AGENT: &str = "0123456789abcdef0123456789abcdef";
const RECIPIENT: &str = "abcdefabcdefabcdefabcdefabcdefab";
const ATTACHMENT: &str = "fedcba9876543210fedcba9876543210";
const TOKEN: &str = "00112233445566778899aabbccddeeff";

fn registered(fixture: &Fixture) {
    fixture.answer(
        "register",
        Answer::json(
            200,
            json!({"agent_id":AGENT,"credential":"fixture-agent-key"}),
        ),
    );
}

fn reply(extra: Value) -> Answer {
    let mut value = json!({"generation":1,"pending_count":0,"pending_preview":[]});
    value
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Answer::json(200, value)
}

fn claim(wake_id: i64, thread: &str, env: &str) -> Value {
    json!({"wake_id": wake_id, "message_id": format!("m-{wake_id}"), "token": TOKEN,
           "agent_id": RECIPIENT, "thread_id": thread, "env": env, "generation": 3,
           "count": 1})
}

fn cli_name() -> &'static str {
    if cfg!(windows) { "t3.cmd" } else { "t3" }
}

/// An executor shim's config; its CLI path is `<home>/.t3/bin/<t3>`.
fn executor_config(fixture: &Fixture, home: &Home) -> pseudolife_stdio::board::adapter::Config {
    let mut config = adapter_config(fixture, home);
    config.codex = false;
    config.host = Detected::None;
    config.bindings = Some(home.0.join("routes"));
    config.attachment = Some(ATTACHMENT.into());
    config.executor = Some(Executor {
        cli: home.0.join(".t3").join("bin").join(cli_name()),
        env: ENV.into(),
    });
    config
}

/// The recipient's route binding, as its own shim on this machine wrote it.
fn bind(home: &Home, generation: i64) {
    let path = host::binding_path(&home.0.join("routes"), BANK, RECIPIENT).unwrap();
    host::write_binding(
        &path,
        &host::binding_bytes(RECIPIENT, THREAD, ENV, generation),
    )
    .unwrap();
}

fn reports(fixture: &Fixture) -> Vec<Value> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path.ends_with("/host_report"))
        .map(|request| request.body.clone())
        .collect()
}

fn headers_of(fixture: &Fixture, action: &str) -> Vec<String> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path.ends_with(action))
        .map(|request| request.headers.to_ascii_lowercase())
        .collect()
}

/// Every file under `home`, read as bytes and joined, for a token search.
fn everything_written(home: &Home) -> String {
    fn walk(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    let mut out = String::new();
    walk(&home.0, &mut out);
    out
}

/// A fake CLI that records that it ran and answers like T3's own.
fn fake_cli(home: &Home) -> PathBuf {
    let bin = home.0.join(".t3").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join(cli_name());
    let json = format!(r#"{{"threadId":"{THREAD}","runId":"run-7","delivery":"started"}}"#);
    #[cfg(windows)]
    std::fs::write(
        &path,
        format!(
            "@echo off\r\nfindstr \"^\" >nul\r\n>\"%~dp0ran.txt\" echo ran\r\necho {json}\r\nexit /b 0\r\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let body = format!(
            "#!/bin/sh\ncat >/dev/null\necho ran > \"$(dirname \"$0\")/ran.txt\"\nprintf '%s\\n' '{json}'\n"
        );
        // A shell writes it, so no descriptor of this process names the
        // file when another test forks (ETXTBSY).
        assert!(
            std::process::Command::new("/bin/sh")
                .args(["-c", "printf '%s' \"$2\" > \"$1\"", "sh"])
                .arg(&path)
                .arg(&body)
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn ran(home: &Home) -> bool {
    home.0.join(".t3").join("bin").join("ran.txt").exists()
}

#[tokio::test]
async fn only_a_declared_executor_asks_for_claims() {
    for declared in [true, false] {
        let fixture = Fixture::new(0);
        registered(&fixture);
        fixture.answer("heartbeat", reply(json!({})));
        let home = Home::new();
        let mut config = executor_config(&fixture, &home);
        if !declared {
            config.executor = None;
        }
        let adapter = Adapter::enter(config).await.unwrap();
        adapter.heartbeat().await.unwrap();
        let beat = &headers_of(&fixture, "/heartbeat")[0];
        assert_eq!(beat.contains("x-pl-host-claims: strip"), declared, "{beat}");
        assert_eq!(adapter.executes(), declared);
        adapter.close().await;
    }
}

#[tokio::test]
async fn a_claim_this_shim_may_not_carry_is_refused_before_any_fence() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    // A binding for another generation matches nothing.
    bind(&home, 2);
    fixture.answer(
        "heartbeat",
        reply(json!({"host_claims": [
            claim(1, THREAD, ENV),
            claim(2, THREAD, "00000000-0000-4000-8000-0000000000e2"),
            claim(3, "-x", ENV),
        ]})),
    );
    for _ in 0..3 {
        fixture.answer("host_report", reply(json!({"state": "not_started"})));
    }
    let adapter = Adapter::enter(executor_config(&fixture, &home))
        .await
        .unwrap();
    adapter.heartbeat().await.unwrap();
    fixture
        .wait_within("/host_report", 3, Duration::from_secs(5))
        .await;
    let mut seen: Vec<(i64, String, String)> = reports(&fixture)
        .iter()
        .map(|r| {
            (
                r["wake_id"].as_i64().unwrap(),
                r["state"].as_str().unwrap().to_owned(),
                r["error"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            (1, "not_started".into(), "no_binding".into()),
            (2, "not_started".into(), "other_env".into()),
            (3, "not_started".into(), "thread_id".into()),
        ]
    );
    // No fence, no CLI, and the claim's token reached no file this shim
    // writes (the digest, the agent and state files).
    assert!(reports(&fixture).iter().all(|r| r["state"] != "spawning"));
    assert!(!ran(&home));
    assert!(!everything_written(&home).contains(TOKEN));
    adapter.close().await;
}

#[tokio::test]
async fn the_cli_starts_only_after_a_fence_that_says_launch() {
    // Near-misses: `launch: false`, which the daemon decided and recorded;
    // a refused fence; and a fence whose reply was lost (a 5xx) after the
    // daemon committed it, so the retry is refused. With no answer the shim
    // says it never launched (`not_started`, `late`, no fault), which the
    // daemon takes from claimed and from spawning alike, instead of leaving
    // the ring to lapse to a false `unknown`.
    let refused = || Answer::json(409, json!({"error": "host_report_refused"}));
    let cases: Vec<(Vec<Answer>, Vec<&str>)> = vec![
        (
            vec![reply(json!({"launch": false, "outcome": "satisfied",
                     "receipt": {"decision": "not_needed", "reason": "host_satisfied"}}))],
            vec!["spawning"],
        ),
        (vec![refused()], vec!["spawning", "not_started"]),
        (
            vec![
                Answer::json(503, json!({"error": "unavailable"})),
                refused(),
            ],
            vec!["spawning", "spawning", "not_started"],
        ),
    ];
    for (answers, expected) in cases {
        let fixture = Fixture::new(0);
        registered(&fixture);
        let home = Home::new();
        fake_cli(&home);
        bind(&home, 3);
        for answer in answers {
            fixture.answer("host_report", answer);
        }
        let adapter = Adapter::enter(executor_config(&fixture, &home))
            .await
            .unwrap();
        let mut carried = adapter.carry(vec![claim(4, THREAD, ENV)], tokio::time::Instant::now());
        let mut progress = carried.remove(0).progress;
        tokio::time::timeout(Duration::from_secs(5), progress.wait_for(|p| p.done))
            .await
            .unwrap()
            .unwrap();
        let sent = reports(&fixture);
        let states: Vec<&str> = sent.iter().map(|r| r["state"].as_str().unwrap()).collect();
        assert_eq!(states, expected, "{sent:?}");
        if expected.last() == Some(&"not_started") {
            assert_eq!(sent.last().unwrap()["error"], json!("late"));
        }
        assert!(!ran(&home));
        adapter.close().await;
    }
}

#[tokio::test]
async fn a_claim_past_its_launch_window_is_reported_late_without_a_fence() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    fake_cli(&home);
    bind(&home, 3);
    fixture.answer("host_report", reply(json!({"state": "not_started"})));
    let adapter = Adapter::enter(executor_config(&fixture, &home))
        .await
        .unwrap();
    let long_ago = tokio::time::Instant::now() - Duration::from_secs(26);
    let mut carried = adapter.carry(vec![claim(5, THREAD, ENV)], long_ago);
    let mut progress = carried.remove(0).progress;
    tokio::time::timeout(Duration::from_secs(5), progress.wait_for(|p| p.done))
        .await
        .unwrap()
        .unwrap();
    let sent = reports(&fixture);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["state"], json!("not_started"));
    assert_eq!(sent[0]["error"], json!("late"));
    assert!(!ran(&home));
    adapter.close().await;
}

#[tokio::test]
async fn a_fenced_claim_runs_the_cli_and_reports_sent_with_its_run_id() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    fake_cli(&home);
    bind(&home, 3);
    fixture.answer(
        "host_report",
        reply(json!({"launch": true,
                     "receipt": {"decision": "rung", "reason": "host_starting"}})),
    );
    let final_receipt = json!({"decision": "rung", "reason": "host_sent", "route": "t3"});
    fixture.answer(
        "host_report",
        reply(json!({"state": "sent", "receipt": final_receipt})),
    );
    let adapter = Adapter::enter(executor_config(&fixture, &home))
        .await
        .unwrap();
    let mut carried = adapter.carry(vec![claim(6, THREAD, ENV)], tokio::time::Instant::now());
    assert_eq!(carried[0].message_id, "m-6");
    let mut progress = carried.remove(0).progress;
    tokio::time::timeout(Duration::from_secs(40), progress.wait_for(|p| p.done))
        .await
        .unwrap()
        .unwrap();
    assert!(ran(&home));
    let sent = reports(&fixture);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0]["state"], json!("spawning"));
    assert_eq!(sent[1]["state"], json!("sent"));
    assert_eq!(sent[1]["run_id"], json!("run-7"));
    assert_eq!(sent[1]["token"], json!(TOKEN));
    assert_eq!(progress.borrow().receipt, Some(final_receipt));
    adapter.close().await;
}
