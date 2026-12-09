//! The shim's side of the T3 ring agreement (spec 2026-12-09 board wake,
//! phase 2a: §4.1, §4.5; tests 7, 9 and 19a): the `<key>.t3` marker and the
//! early `<key>.agent`, one attachment id per process, phase 2a's attach and
//! heartbeat fields and their skew tier, the offer and confirm steps, and
//! standing down. Thread and environment ids are synthetic placeholders.
mod board_fixture;
use board_fixture::*;
use pseudolife_stdio::board::adapter::Adapter;
use pseudolife_stdio::board::host::{self, Detected};
use pseudolife_stdio::board::t3_exec::Executor;
use serde_json::{Value, json};
use std::time::Duration;

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const AGENT: &str = "0123456789abcdef0123456789abcdef";
const ATTACHMENT: &str = "fedcba9876543210fedcba9876543210";
const OTHER: &str = "11111111111111111111111111111111";

fn route() -> Detected {
    Detected::Route {
        thread_id: THREAD.into(),
        env: ENV.into(),
    }
}

fn bodies(fixture: &Fixture, action: &str) -> Vec<Value> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path.ends_with(action))
        .map(|request| request.body.clone())
        .collect()
}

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

/// A T3 provider shim's config: a route, a digest, the board's attachment id.
fn t3_config(fixture: &Fixture, home: &Home) -> pseudolife_stdio::board::adapter::Config {
    let mut config = adapter_config(fixture, home);
    config.codex = false;
    config.ring = true;
    config.host = route();
    config.bindings = Some(home.0.join("routes"));
    config.attachment = Some(ATTACHMENT.into());
    config.stand_down = true;
    config
}

fn digest(home: &Home) -> std::path::PathBuf {
    home.0.join("digest.txt")
}
fn file(home: &Home, extension: &str) -> std::path::PathBuf {
    digest(home).with_extension(extension)
}
fn read(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[tokio::test]
async fn the_marker_and_agent_file_are_on_disk_before_the_attach_request() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let (held, mut gate) = reply(json!({"host":{"kind":"t3","generation":2}})).gated();
    fixture.answer("attach", held);
    let home = Home::new();
    let config = t3_config(&fixture, &home);
    let entering = tokio::spawn(Adapter::enter(config));
    gate.wait().await;
    // The attach request is held: both files already name this session.
    assert_eq!(
        read(&file(&home, "t3")).as_deref(),
        Some(format!("{ATTACHMENT}\n\n\n").as_str())
    );
    assert_eq!(
        read(&file(&home, "agent")).as_deref(),
        Some(format!("{AGENT}\n").as_str())
    );
    gate.release();
    let adapter = entering.await.unwrap().unwrap();
    // The reply adds the attachment generation and the admission.
    assert_eq!(
        read(&file(&home, "t3")).as_deref(),
        Some(format!("{ATTACHMENT}\n1\nadmitted\n").as_str())
    );
    assert_eq!(
        bodies(&fixture, "/attach")[0]["attachment_id"],
        json!(ATTACHMENT)
    );
    adapter.close().await;
}

#[tokio::test]
async fn a_refused_route_or_no_host_writes_no_marker() {
    // Near-misses: a shim-refused route and a non-T3 session.
    for detected in [Detected::Refused("nested_session"), Detected::None] {
        let fixture = Fixture::new(0);
        registered(&fixture);
        let home = Home::new();
        let mut config = t3_config(&fixture, &home);
        config.host = detected;
        let adapter = Adapter::enter(config).await.unwrap();
        assert!(!file(&home, "t3").exists());
        let attach = &bodies(&fixture, "/attach")[0];
        assert!(attach.get("stand_down").is_none());
        assert!(attach.get("turn").is_none());
        adapter.close().await;
    }
}

#[tokio::test]
async fn every_attach_attempt_carries_the_one_attachment_id() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    // The first start finds the previous attachment's lease still live.
    fixture.answer(
        "attach",
        Answer::json(409, json!({"error":"attachment_busy"})),
    );
    let home = Home::new();
    let config = t3_config(&fixture, &home);
    let failure = Adapter::enter(config.clone()).await.err().unwrap();
    assert_eq!(failure.code, "attachment_busy");
    let adapter = Adapter::enter(config).await.unwrap();
    let ids: Vec<Value> = bodies(&fixture, "/attach")
        .iter()
        .map(|body| body["attachment_id"].clone())
        .collect();
    assert_eq!(ids, vec![json!(ATTACHMENT), json!(ATTACHMENT)]);
    adapter.close().await;
}

#[tokio::test]
async fn attach_carries_stand_down_the_executor_and_the_hooks_turn_values() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    std::fs::write(file(&home, "turn-seq"), "41\n").unwrap();
    std::fs::write(file(&home, "turn-end"), format!("40\n{OTHER}\n7\nstop\n")).unwrap();
    let mut config = t3_config(&fixture, &home);
    config.executor = Some(Executor {
        cli: home.0.join("t3.cmd"),
        env: ENV.into(),
    });
    let adapter = Adapter::enter(config).await.unwrap();
    let attach = &bodies(&fixture, "/attach")[0];
    assert_eq!(attach["stand_down"], json!(true));
    assert_eq!(attach["executor"], json!({"env": ENV}));
    assert_eq!(attach["turn"], json!(41));
    assert_eq!(
        attach["turn_end"],
        json!({"turn": 40, "attachment": OTHER, "generation": 7})
    );
    assert!(attach.get("binding").is_none());
    adapter.close().await;
}

#[tokio::test]
async fn a_shim_whose_wake_hook_is_off_says_stand_down_false() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let mut config = t3_config(&fixture, &home);
    config.stand_down = false;
    let adapter = Adapter::enter(config).await.unwrap();
    assert_eq!(bodies(&fixture, "/attach")[0]["stand_down"], json!(false));
    adapter.close().await;
}

#[tokio::test]
async fn a_phase_1_daemon_refusing_the_new_fields_keeps_host_and_the_ring_fields() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"unexpected_parameter"})),
    );
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    adapter.reattach().await.unwrap();
    let attach = bodies(&fixture, "/attach");
    assert_eq!(attach[0]["stand_down"], json!(true));
    // First tier: only phase 2a's fields go; host and the ring fields stay.
    for body in &attach[1..] {
        assert!(body.get("stand_down").is_none());
        assert!(body.get("turn").is_none());
        assert_eq!(body["host"]["kind"], json!("t3"));
        assert_eq!(body["ring"], json!(true));
        assert!(body.get("ring_armed_until").is_some());
    }
    assert_eq!(attach.len(), 3);
    adapter.close().await;
}

#[tokio::test]
async fn a_shape_refusal_of_a_new_field_drops_the_new_fields_and_keeps_host() {
    // A daemon whose validator for a phase 2a field differs from this
    // shim's refuses it by its own code, not `unexpected_parameter`: the
    // same first tier applies, so the session keeps its board and host.
    for code in [
        "invalid_stand_down",
        "invalid_executor",
        "invalid_binding",
        "invalid_turn",
        "invalid_turn_end",
    ] {
        let fixture = Fixture::new(0);
        registered(&fixture);
        fixture.answer("attach", Answer::json(400, json!({"error":code})));
        let home = Home::new();
        let adapter = Adapter::enter(t3_config(&fixture, &home))
            .await
            .unwrap_or_else(|_| panic!("{code}: the attach failed"));
        let attach = bodies(&fixture, "/attach");
        assert_eq!(attach.len(), 2, "{code}");
        assert!(attach[1].get("stand_down").is_none(), "{code}");
        assert!(attach[1].get("turn").is_none(), "{code}");
        assert_eq!(attach[1]["host"]["kind"], json!("t3"), "{code}");
        // The heartbeat sends none of them again from this process.
        adapter.heartbeat().await.unwrap();
        let beat = &bodies(&fixture, "/heartbeat")[0];
        assert!(beat.get("turn").is_none(), "{code}");
        adapter.close().await;
    }
}

#[tokio::test]
async fn a_shape_refusal_at_the_heartbeat_drops_the_new_fields() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    std::fs::write(file(&home, "turn-seq"), "3\n").unwrap();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    fixture.answer(
        "heartbeat",
        Answer::json(400, json!({"error":"invalid_turn"})),
    );
    adapter
        .heartbeat()
        .await
        .expect("the beat retried without the new fields");
    let beats = bodies(&fixture, "/heartbeat");
    assert_eq!(beats[0]["turn"], json!(3));
    assert!(beats[1].get("turn").is_none());
    assert!(beats[1].get("ring_armed_until").is_some());
    adapter.close().await;
}

#[tokio::test]
async fn an_older_daemon_drops_the_new_fields_then_host() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    for _ in 0..2 {
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"unexpected_parameter"})),
        );
    }
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    let attach = bodies(&fixture, "/attach");
    assert_eq!(attach.len(), 3);
    assert!(attach[1].get("stand_down").is_none());
    assert!(attach[1].get("host").is_some());
    assert!(attach[2].get("host").is_none());
    assert_eq!(attach[2]["ring"], json!(true));
    adapter.close().await;
}

#[tokio::test]
async fn a_refused_heartbeat_drops_the_new_fields_before_the_ring_deadline() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    std::fs::write(file(&home, "turn-seq"), "3\n").unwrap();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    fixture.answer(
        "heartbeat",
        Answer::json(400, json!({"error":"unexpected_parameter"})),
    );
    adapter.heartbeat().await.unwrap();
    adapter.heartbeat().await.unwrap();
    let beats = bodies(&fixture, "/heartbeat");
    assert_eq!(beats[0]["turn"], json!(3));
    assert!(beats[1].get("turn").is_none());
    // Near-miss: today's listener deadline is kept.
    assert!(beats[1].get("ring_armed_until").is_some());
    assert!(beats[2].get("turn").is_none());
    adapter.close().await;
}

fn bound(home: &Home) -> std::path::PathBuf {
    home.0.join("routes").join(BANK).join(AGENT)
}

#[tokio::test]
#[cfg_attr(windows, ignore = "atomic replace: run on the Windows dev VM")]
async fn an_offer_writes_the_binding_and_confirms_with_an_immediate_heartbeat() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer(
        "attach",
        reply(json!({"host":{"kind":"t3","generation":3},"ring_offer":{"generation":3}})),
    );
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    // At once, not at the 20 s beat.
    fixture
        .wait_within("/heartbeat", 1, Duration::from_secs(3))
        .await;
    let beat = &bodies(&fixture, "/heartbeat")[0];
    assert_eq!(beat["binding"], json!(3));
    assert!(beat.get("stand_down").is_none());
    let binding = host::read_binding(&bound(&home)).expect("the binding");
    assert_eq!(binding.generation, 3);
    assert_eq!(binding.thread_id, THREAD);
    adapter.close().await;
}

#[tokio::test]
async fn a_failed_binding_write_says_stand_down_false_at_once() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer(
        "attach",
        reply(json!({"host":{"kind":"t3","generation":3},"ring_offer":{"generation":3}})),
    );
    let home = Home::new();
    // The bindings folder cannot be made: a file stands in its place.
    std::fs::write(home.0.join("routes"), b"not a folder").unwrap();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    fixture
        .wait_within("/heartbeat", 1, Duration::from_secs(3))
        .await;
    let beat = &bodies(&fixture, "/heartbeat")[0];
    assert_eq!(beat["stand_down"], json!(false));
    assert!(beat.get("binding").is_none());
    adapter.close().await;
}

fn rung(extra: Value) -> Answer {
    let mut value = json!({"generation":1,"pending_count":1,"pending_preview":[],
        "wake":{"decision":"rung","reason":"anyone","ring_at":1.0}});
    value
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Answer::json(200, value)
}

#[tokio::test]
async fn a_stood_down_session_writes_no_ring_and_a_reply_without_ring_via_rearms() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer("attach", rung(json!({"ring_via":"t3"})));
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!file(&home, "ring").exists(), "a stood-down session rang");
    // The next reply lacks ring_via: the listeners re-arm at once.
    fixture.answer("heartbeat", rung(json!({})));
    adapter.heartbeat().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !file(&home, "ring").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the re-armed listener rang");
    adapter.close().await;
}

#[tokio::test]
async fn a_listener_ring_served_before_the_stand_down_still_lands() {
    // The daemon served a staggered listener ring, then activated the T3
    // path before it was due. Activation moves only unserved rings, so this
    // one stays the listener's: dropping it would lose the wake.
    let fixture = Fixture::new(0);
    registered(&fixture);
    let due = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        + 1.0;
    let mut staggered = json!({"generation":1,"pending_count":1,"pending_preview":[],
        "wake":{"decision":"rung","reason":"anyone","ring_at":due}});
    fixture.answer("attach", Answer::json(200, staggered.clone()));
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    staggered["ring_via"] = json!("t3");
    fixture.answer("heartbeat", Answer::json(200, staggered));
    adapter.heartbeat().await.unwrap();
    assert!(!file(&home, "ring").exists(), "rang before it was due");
    tokio::time::timeout(Duration::from_secs(4), async {
        while !file(&home, "ring").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the ring served before the stand-down landed");
    adapter.close().await;
}

#[tokio::test]
async fn a_listening_session_still_rings() {
    // Near-miss for the test above: no ring_via from the start.
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer("attach", rung(json!({})));
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !file(&home, "ring").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the listener rang");
    adapter.close().await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "atomic replace: run on the Windows dev VM")]
async fn a_resumed_process_confirms_its_saved_binding_in_its_first_attach() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let path = bound(&home);
    host::write_binding(&path, &host::binding_bytes(AGENT, THREAD, ENV, 4)).unwrap();
    fixture.answer("attach", rung(json!({"ring_via":"t3"})));
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    let attach = &bodies(&fixture, "/attach")[0];
    assert_eq!(attach["binding"], json!(4));
    assert_eq!(attach["stand_down"], json!(true));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !file(&home, "ring").exists(),
        "the resumed process armed a listener"
    );
    adapter.close().await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "atomic replace: run on the Windows dev VM")]
async fn a_binding_for_another_route_is_not_confirmed() {
    // Near-miss: the saved binding names another thread.
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    host::write_binding(
        &bound(&home),
        &host::binding_bytes(AGENT, "mcp:other", ENV, 4),
    )
    .unwrap();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    assert!(bodies(&fixture, "/attach")[0].get("binding").is_none());
    adapter.close().await;
}

#[tokio::test]
async fn a_clean_close_removes_agent_and_marker_only_while_the_marker_is_its_own() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    std::fs::write(file(&home, "turn-seq"), "9\n").unwrap();
    std::fs::write(file(&home, "turn-end"), "9\n\n\nstop\n").unwrap();
    adapter.close().await;
    assert!(!file(&home, "agent").exists());
    assert!(!file(&home, "t3").exists());
    // The hooks' counters survive a clean close.
    assert!(file(&home, "turn-seq").exists());
    assert!(file(&home, "turn-end").exists());

    // A successor wrote its marker before this process closed.
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    std::fs::write(file(&home, "t3"), format!("{OTHER}\n\n\n")).unwrap();
    adapter.close().await;
    assert!(file(&home, "agent").exists());
    assert_eq!(
        read(&file(&home, "t3")).as_deref(),
        Some(format!("{OTHER}\n\n\n").as_str())
    );
}

#[tokio::test]
async fn a_shim_without_a_marker_removes_agent_at_close_as_today() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let mut config = t3_config(&fixture, &home);
    config.host = Detected::None;
    let adapter = Adapter::enter(config).await.unwrap();
    assert!(file(&home, "agent").exists());
    adapter.close().await;
    assert!(!file(&home, "agent").exists());
}

#[tokio::test]
async fn a_missing_marker_and_agent_file_are_rewritten_by_the_next_reply() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    fixture.answer(
        "attach",
        reply(json!({"host":{"kind":"t3","generation":2}})),
    );
    let home = Home::new();
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    std::fs::remove_file(file(&home, "t3")).unwrap();
    std::fs::remove_file(file(&home, "agent")).unwrap();
    adapter.heartbeat().await.unwrap();
    assert_eq!(
        read(&file(&home, "t3")).as_deref(),
        Some(format!("{ATTACHMENT}\n1\nadmitted\n").as_str())
    );
    assert!(file(&home, "agent").exists());
    adapter.close().await;
}

#[tokio::test]
async fn the_sweep_removes_a_stale_marker_but_keeps_the_hooks_counters() {
    let fixture = Fixture::new(0);
    registered(&fixture);
    let home = Home::new();
    let old = std::time::SystemTime::now() - Duration::from_secs(2 * 86400);
    for name in ["gone.t3", "gone.turn", "gone.turn-seq", "gone.turn-end"] {
        let path = home.0.join(name);
        std::fs::write(&path, "1\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let adapter = Adapter::enter(t3_config(&fixture, &home)).await.unwrap();
    assert!(!home.0.join("gone.t3").exists());
    assert!(!home.0.join("gone.turn").exists());
    assert!(home.0.join("gone.turn-seq").exists());
    assert!(home.0.join("gone.turn-end").exists());
    adapter.close().await;
}
