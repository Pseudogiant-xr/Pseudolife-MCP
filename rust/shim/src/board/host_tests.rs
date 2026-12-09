//! Spec 2026-12-09 board wake, §7 phase 1: test 2 (detection, shim side)
//! and test 4 (the local binding). Thread and environment ids here are
//! synthetic placeholders.

use super::*;
use std::collections::HashMap;
use std::ffi::OsString;

/// A fresh folder under the system temp folder, removed on drop.
struct Scratch(PathBuf);
impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-host-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const UUID: &str = "00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";

fn env(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), OsString::from(v)))
        .collect()
}

/// A T3 Claude provider shim's names, as probed (spec Appendix A): the
/// session id and messaging socket are present, so a prefix match on
/// `CLAUDE_CODE_SESSION_` would refuse a real provider session.
fn provider(thread: &str) -> HashMap<String, OsString> {
    env(&[
        ("T3CODE_THREAD_ID", thread),
        ("T3CODE_CLI_PATH", "placeholder"),
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_ENTRYPOINT", "t3-code"),
        ("CLAUDE_CODE_SESSION_ID", UUID),
        ("CLAUDE_CODE_MESSAGING_SOCKET", "placeholder"),
        ("CLAUDE_CODE_MESSAGING_TOKEN", "placeholder"),
        ("CLAUDE_AGENT_SDK_VERSION", "0.0.0"),
    ])
}

fn run(vars: &HashMap<String, OsString>, codex: bool) -> Detected {
    detect(
        |name| vars.get(name).cloned(),
        codex,
        false,
        || Some(ENV.to_string()),
    )
}

fn route(thread: &str) -> Detected {
    Detected::Route {
        thread_id: thread.into(),
        env: ENV.into(),
    }
}

#[test]
fn a_t3_claude_provider_shim_offers_every_real_thread_id_shape() {
    for thread in [
        UUID.to_string(),
        format!("mcp:{UUID}"),
        "mcp:launch:0123456789abcdef0123".to_string(),
        "thread:delegated-task:parent-id%3Achild-id".to_string(),
    ] {
        assert_eq!(run(&provider(&thread), false), route(&thread), "{thread}");
    }
}

#[test]
fn a_thread_id_outside_the_character_class_is_refused_by_its_shape() {
    for thread in [
        "has space".to_string(),
        "quote\"d".to_string(),
        "amp&ersand".to_string(),
        "caret^".to_string(),
        "a".repeat(257),
        String::new(),
        // A leading `-` would reach the `t3` CLI as an option.
        "-".to_string(),
        "--help".to_string(),
        format!("-{UUID}"),
    ] {
        assert_eq!(
            run(&provider(&thread), false),
            Detected::Refused("thread_id_shape"),
            "{thread:?}"
        );
    }
    // 256 characters is the bound, not past it (near-miss).
    let longest = "a".repeat(256);
    assert_eq!(run(&provider(&longest), false), route(&longest));
    // Near-miss: `-` anywhere but first is admitted.
    for thread in ["a-", "mcp:-x", "a--b"] {
        assert_eq!(run(&provider(thread), false), route(thread), "{thread}");
    }
}

#[cfg(unix)]
#[test]
fn a_non_unicode_thread_id_is_refused_by_its_shape() {
    use std::os::unix::ffi::OsStringExt;
    let mut vars = provider(UUID);
    vars.insert(
        "T3CODE_THREAD_ID".into(),
        OsString::from_vec(vec![b'a', 0xff]),
    );
    assert_eq!(run(&vars, false), Detected::Refused("thread_id_shape"));
}

#[test]
fn a_missing_environment_id_is_refused() {
    let vars = provider(UUID);
    let detected = detect(|name| vars.get(name).cloned(), false, false, || None);
    assert_eq!(detected, Detected::Refused("no_env_id"));
}

#[test]
fn each_nested_name_alone_refuses_whatever_its_value() {
    for name in NESTED_VARIABLES {
        for value in ["1", "", "0", "false"] {
            let mut vars = provider(UUID);
            vars.insert(name.into(), OsString::from(value));
            assert_eq!(
                run(&vars, false),
                Detected::Refused("nested_session"),
                "{name}={value:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_nested_name_with_a_non_unicode_value_is_still_present() {
    use std::os::unix::ffi::OsStringExt;
    let mut vars = provider(UUID);
    vars.insert(
        "CLAUDE_CODE_EXECPATH".into(),
        OsString::from_vec(vec![0xff]),
    );
    assert_eq!(run(&vars, false), Detected::Refused("nested_session"));
}

#[test]
fn similar_names_are_not_nested_markers() {
    // Near-miss: a prefix or a neighbour of a marker name is not the name.
    for name in [
        "CLAUDE_CODE_EXEC",
        "CLAUDE_CODE_EXECPATHS",
        "CLAUDE_CODE_SESSION_ATTENDED_",
        "CLAUDE_CODE_STARTER",
        "CLAUDE_CODE_CHILD_SESSION",
        "claude_code_execpath",
    ] {
        let mut vars = provider(UUID);
        vars.insert(name.into(), OsString::from("1"));
        assert_eq!(run(&vars, false), route(UUID), "{name}");
    }
}

#[test]
fn a_t3_codex_shim_names_no_marker() {
    let vars = env(&[("T3CODE_THREAD_ID", UUID)]);
    assert_eq!(run(&vars, true), Detected::Refused("no_marker"));
    // Even with a Claude entrypoint inherited, a Codex shim is Codex.
    assert_eq!(run(&provider(UUID), true), Detected::Refused("no_marker"));
}

#[test]
fn a_claude_cli_started_from_a_t3_shell_sends_no_host() {
    // Near-miss: T3CODE_THREAD_ID inherited, entrypoint `cli`.
    let mut vars = provider(UUID);
    vars.insert("CLAUDE_CODE_ENTRYPOINT".into(), OsString::from("cli"));
    assert_eq!(run(&vars, false), Detected::None);
    for entrypoint in ["T3-CODE", "t3-code ", "t3", "claude-desktop", ""] {
        vars.insert("CLAUDE_CODE_ENTRYPOINT".into(), OsString::from(entrypoint));
        assert_eq!(run(&vars, false), Detected::None, "{entrypoint:?}");
    }
}

#[test]
fn no_thread_variable_or_a_shared_host_sends_no_host() {
    let mut vars = provider(UUID);
    vars.remove("T3CODE_THREAD_ID");
    assert_eq!(run(&vars, false), Detected::None);
    let vars = provider(UUID);
    let shared = detect(
        |name| vars.get(name).cloned(),
        false,
        true,
        || Some(ENV.into()),
    );
    assert_eq!(shared, Detected::None);
}

#[test]
fn an_antigravity_session_is_recognised_by_its_acp_bridge_alone() {
    let vars = env(&[
        ("T3CODE_THREAD_ID", UUID),
        ("T3CODE_CLI_PATH", "placeholder"),
        ("T3_ACP_MCP_ENDPOINT", "placeholder"),
    ]);
    assert_eq!(run(&vars, false), route(UUID));
    // With a Claude entrypoint it is not the ACP session.
    let mut vars = vars;
    vars.insert("CLAUDE_CODE_ENTRYPOINT".into(), OsString::from("cli"));
    assert_eq!(run(&vars, false), Detected::None);
}

#[test]
fn the_host_parameter_carries_only_what_was_detected() {
    assert_eq!(Detected::None.parameter(), None);
    assert_eq!(
        Detected::Refused("no_marker").parameter(),
        Some(json!({"kind": "t3", "refused": "no_marker"}))
    );
    assert_eq!(
        route(UUID).parameter(),
        Some(json!({"kind": "t3", "thread_id": UUID, "env": ENV}))
    );
}

#[test]
fn the_environment_id_is_read_under_t3code_home_or_the_default() {
    let home = Path::new("home");
    assert_eq!(
        environment_file(None, home),
        home.join(".t3").join("userdata").join("environment-id")
    );
    assert_eq!(
        environment_file(Some(OsString::new()), home),
        home.join(".t3").join("userdata").join("environment-id")
    );
    assert_eq!(
        environment_file(Some(OsString::from("elsewhere")), home),
        Path::new("elsewhere")
            .join("userdata")
            .join("environment-id")
    );
}

#[test]
fn the_environment_id_file_is_trimmed_and_checked() {
    let folder = Scratch::new("env");
    let file = folder.path().join("environment-id");
    std::fs::write(&file, format!("{ENV}\n")).unwrap();
    assert_eq!(read_environment_id(&file).as_deref(), Some(ENV));
    std::fs::write(&file, format!("  {ENV}\r\n")).unwrap();
    assert_eq!(read_environment_id(&file).as_deref(), Some(ENV));
    for bad in ["", "\n", "has space", "a&b", "-", "-env\n", "--help"] {
        std::fs::write(&file, bad).unwrap();
        assert_eq!(read_environment_id(&file), None, "{bad:?}");
    }
    // Near-miss: `-` inside the id, not first.
    std::fs::write(&file, "env-1\n").unwrap();
    assert_eq!(read_environment_id(&file).as_deref(), Some("env-1"));
    std::fs::write(&file, "a".repeat(2000)).unwrap();
    assert_eq!(read_environment_id(&file), None);
    assert_eq!(read_environment_id(&folder.path().join("missing")), None);
}

#[test]
fn a_binding_path_is_keyed_by_bank_then_agent_and_checks_both() {
    let root = Path::new("root");
    let agent = "0123456789abcdef0123456789abcdef";
    let bank_a = "00000000-0000-4000-8000-00000000000a";
    let bank_b = "00000000-0000-4000-8000-00000000000b";
    let a = binding_path(root, bank_a, agent).unwrap();
    let b = binding_path(root, bank_b, agent).unwrap();
    assert_eq!(a, root.join(bank_a).join(agent));
    assert_ne!(a, b, "two banks' bindings for one agent id collide");
    for (bank, agent) in [
        ("../x", agent),
        (bank_a, "../0123456789abcdef0123456789abcd"),
        ("00000000-0000-4000-8000-00000000000A", agent),
        (bank_a, "0123456789ABCDEF0123456789ABCDEF"),
        (bank_a, ""),
        ("", agent),
    ] {
        assert_eq!(binding_path(root, bank, agent), None, "{bank} {agent}");
    }
    assert_eq!(
        bindings_root(Path::new("home")),
        Path::new("home").join(".pseudolife-mcp").join("t3-routes")
    );
}

#[test]
fn only_an_admitted_reply_yields_a_generation() {
    assert_eq!(
        admitted_generation(&json!({"host": {"kind": "t3", "generation": 3}})),
        Some(3)
    );
    for reply in [
        json!({}),
        json!({"host": null}),
        json!({"host": {"kind": "t3", "refused": "duplicate_route"}}),
        json!({"host": {"kind": "t3", "refused": "x", "generation": 3}}),
        json!({"host": {"kind": "other", "generation": 3}}),
        json!({"host": {"kind": "t3", "generation": 0}}),
        json!({"host": {"kind": "t3", "generation": "3"}}),
    ] {
        assert_eq!(admitted_generation(&reply), None, "{reply}");
    }
}

/// The real write runs through the board's private-file primitives
/// (owner-only folder, atomic replace). Windows is covered on the Windows
/// dev VM (`cargo test -- --ignored`), not on `windows-latest`, so no new
/// hosted test rests on a real atomic replace there.
#[cfg_attr(windows, ignore = "atomic replace: run on the Windows dev VM")]
#[test]
fn a_binding_is_written_privately_and_rewritten_only_when_it_changes() {
    let folder = Scratch::new("binding");
    let root = bindings_root(folder.path());
    let agent = "0123456789abcdef0123456789abcdef";
    let bank_a = "00000000-0000-4000-8000-00000000000a";
    let bank_b = "00000000-0000-4000-8000-00000000000b";
    let a = binding_path(&root, bank_a, agent).unwrap();
    let b = binding_path(&root, bank_b, agent).unwrap();
    let first = binding_bytes(agent, UUID, ENV, 1);
    write_binding(&a, &first).unwrap();
    write_binding(&b, &binding_bytes(agent, "other-thread", ENV, 7)).unwrap();
    let written: Value = serde_json::from_slice(&std::fs::read(&a).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"version": 1, "agent_id": agent, "thread_id": UUID, "env": ENV, "generation": 1})
    );
    // The same route again writes nothing new; a new generation replaces it.
    let before = std::fs::metadata(&a).unwrap().modified().unwrap();
    write_binding(&a, &first).unwrap();
    assert_eq!(std::fs::metadata(&a).unwrap().modified().unwrap(), before);
    write_binding(&a, &binding_bytes(agent, UUID, ENV, 2)).unwrap();
    let written: Value = serde_json::from_slice(&std::fs::read(&a).unwrap()).unwrap();
    assert_eq!(written["generation"], json!(2));
    let other: Value = serde_json::from_slice(&std::fs::read(&b).unwrap()).unwrap();
    assert_eq!(other["generation"], json!(7));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&a), 0o600);
        assert_eq!(mode(a.parent().unwrap()), 0o700);
    }
}

#[test]
fn a_binding_parses_only_in_the_shape_it_was_written() {
    const AGENT: &str = "0123456789abcdef0123456789abcdef";
    let written = binding_bytes(AGENT, "mcp:a%3Ab", ENV, 4);
    assert_eq!(
        parse_binding(&written),
        Some(Binding {
            agent_id: AGENT.into(),
            thread_id: "mcp:a%3Ab".into(),
            env: ENV.into(),
            generation: 4,
        })
    );
    let shapes = [
        // Re-serialised with other spacing, or no final newline.
        written[..written.len() - 1].to_vec(),
        format!(
            "{{ \"version\": 1, \"agent_id\": \"{AGENT}\", \"thread_id\": \"t\", \"env\": \"{ENV}\", \"generation\": 4 }}\n"
        )
        .into_bytes(),
        binding_bytes(AGENT, "-t", ENV, 4),
        binding_bytes(AGENT, "a b", ENV, 4),
        binding_bytes("ABC", "t", ENV, 4),
        binding_bytes(AGENT, "t", ENV, 0),
        br#"{"version":2,"agent_id":"x"}"#.to_vec(),
        b"not json".to_vec(),
    ];
    for bytes in shapes {
        assert_eq!(
            parse_binding(&bytes),
            None,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn offers_and_ring_via_are_read_only_in_their_shapes() {
    assert_eq!(
        offered_generation(&json!({"ring_offer": {"generation": 3}})),
        Some(3)
    );
    for reply in [
        json!({}),
        json!({"ring_offer": 3}),
        json!({"ring_offer": {"generation": 0}}),
        json!({"ring_offer": {"generation": "3"}}),
    ] {
        assert_eq!(offered_generation(&reply), None, "{reply}");
    }
    assert!(rings_via_t3(&json!({"ring_via": "t3"})));
    assert!(!rings_via_t3(&json!({"ring_via": "listener"})));
    assert!(!rings_via_t3(&json!({})));
}
