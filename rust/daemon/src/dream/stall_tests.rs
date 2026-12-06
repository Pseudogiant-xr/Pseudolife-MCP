//! `StallTracker` and the stall wording against the committed snapshots in
//! `harness/goldens/stall-tracker.json` (recorded from Python's
//! `DreamStallTracker` before the freeze; its generator retired with the
//! oracle, and the texts and lines moved on purpose with the cause wording
//! of 6 December 2026): every scripted sequence replayed on the same clock,
//! the answer and the snapshot compared after each step.

use serde_json::{Map, Value};

use super::{
    PrimaryProbe, StallTracker, minute_at_offset, stall_line_with, stall_notice_text_with,
};

const GOLDEN: &str = include_str!("../../harness/goldens/stall-tracker.json");

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("golden parses")
}

/// Numbers compared by value (`arbitrary_precision` keeps their text).
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => {
            let f: f64 = n.to_string().parse().unwrap();
            serde_json::json!(f)
        }
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        other => other.clone(),
    }
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[test]
fn every_sequence_matches_python_step_by_step() {
    let mut failures = Vec::new();
    for (name, steps) in golden()["sequences"].as_object().unwrap() {
        let mut t = StallTracker::default();
        for (i, step) in steps.as_array().unwrap().iter().enumerate() {
            let now = step["now"].as_f64().unwrap();
            let args = step["args"].as_array().unwrap();
            let got = match step["op"].as_str().unwrap() {
                "record" => {
                    let probe = args.get(2).filter(|p| !p.is_null()).map(|p| PrimaryProbe {
                        reason: p["reason"].as_str().unwrap().to_string(),
                        cause: p["cause"].as_str().unwrap_or("").to_string(),
                        error: p["error"].as_str().unwrap().to_string(),
                        detail: p.get("detail").and_then(Value::as_str).map(String::from),
                        url: p.get("url").and_then(Value::as_str).map(String::from),
                        fallback_resolves: p["fallback_resolves"].as_bool().unwrap(),
                        provider: p.get("provider").and_then(Value::as_str).map(String::from),
                        shim_user: p.get("shim_user").and_then(Value::as_str).map(String::from),
                        shim_host: p.get("shim_host").and_then(Value::as_str).map(String::from),
                    });
                    t.record_at(
                        &obj(&args[0]),
                        args[1].as_bool().unwrap(),
                        probe.as_ref(),
                        args.get(3).and_then(Value::as_str),
                        now,
                    );
                    Value::Null
                }
                "overdue" => {
                    t.check_overdue_at(
                        args[0].as_i64().unwrap(),
                        args[1].as_i64().unwrap(),
                        args[2].as_bool().unwrap(),
                        args[3].as_f64().unwrap(),
                        now,
                    );
                    Value::Null
                }
                "take" => match t.take_notice_at(args[0].as_f64().unwrap(), now) {
                    Some((kind, record)) => serde_json::json!([kind, record]),
                    None => Value::Null,
                },
                "mark" => {
                    t.mark_noticed_at(args[0].as_str().unwrap(), now);
                    Value::Null
                }
                other => panic!("unknown op {other}"),
            };
            let (stall, last_stall) = t.snapshot();
            let snap = serde_json::json!({"stall": stall, "last_stall": last_stall});
            if norm(&got) != norm(&step["got"]) {
                failures.push(format!("{name}[{i}] answer: {got} != {}", step["got"]));
            }
            if norm(&snap) != norm(&step["snapshot"]) {
                failures.push(format!(
                    "{name}[{i}] snapshot: {snap} != {}",
                    step["snapshot"]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_notice_text_matches_python_at_fixed_offsets() {
    for case in golden()["texts"].as_array().unwrap() {
        let offset = i32::try_from(case["offset"].as_i64().unwrap()).unwrap();
        let text = stall_notice_text_with(
            case["kind"].as_str().unwrap(),
            &obj(&case["record"]),
            |ts| minute_at_offset(ts, offset),
        );
        assert_eq!(text, case["text"].as_str().unwrap(), "{case}");
    }
}

/// `dream_stall_line(stall, where)`: the session-start line and
/// `dream_status`' `stall_notice`, signed-out records included.
#[test]
fn every_stall_line_matches_python_at_fixed_offsets() {
    for case in golden()["lines"].as_array().unwrap() {
        let offset = i32::try_from(case["offset"].as_i64().unwrap()).unwrap();
        let record = obj(&case["record"]);
        let line = stall_line_with(Some(&record), case["where"].as_str(), |ts| {
            minute_at_offset(ts, offset)
        });
        assert_eq!(line, case["line"].as_str().unwrap(), "{case}");
    }
}

// ---------------------------------------------------------------------------
// The cause and the fix on every surface (W187, 6 December 2026)
// ---------------------------------------------------------------------------

fn line_of(record: Value) -> String {
    stall_line_with(Some(&obj(&record)), None, |_| "<m>".to_string())
}

/// The record a signed-out Claude shim leaves while the fallback serves, as
/// the maintainer's daemon held it on 6 December 2026.
fn signed_out_fallback() -> Value {
    serde_json::json!({"since": 1.0, "reason": "served_by_fallback", "cause": "signed_out",
        "consecutive_failures": 4, "last_error": "primary /health HTTP 503 (login_required)",
        "provider": "claude", "shim_user": "root", "shim_host": null,
        "endpoint": "http://host.docker.internal:8082/v1"})
}

/// The session-start line names the cause and the fix, and is the same text
/// `dream_status` serves as `stall_line` for the same record.
#[test]
fn the_session_start_line_names_a_signed_out_cli_and_its_fix() {
    let record = signed_out_fallback();
    let line = line_of(record.clone());
    assert_eq!(
        line,
        "Pseudolife-MCP: dream primary extractor down since <m> (served_by_fallback): the \
         Claude Code CLI is signed out on the machine running the Pseudolife daemon, so the \
         fallback is serving; sign it in there as root: run `claude auth login` (or `claude`, \
         then `/login`); `claude auth status` confirms it."
    );
    assert_eq!(
        crate::briefing::dream_stall_line_with_for_tests(&record, |_| "<m>".to_string()),
        line
    );
}

/// Each cause the probe or the extract call recorded is named, with the URL
/// the daemon tried and the one fix.
#[test]
fn every_recorded_cause_is_named_with_its_fix() {
    let url = "http://host.docker.internal:8082/v1";
    let base = |reason: &str, cause: &str, error: &str| {
        serde_json::json!({"since": 1.0, "reason": reason, "cause": cause,
            "consecutive_failures": 2, "last_error": error, "endpoint": url})
    };
    let cases = [
        (
            base(
                "served_by_fallback",
                "connection_refused",
                "primary connection refused",
            ),
            "Pseudolife-MCP: dream primary extractor down since <m> (served_by_fallback): the \
             primary extractor at http://host.docker.internal:8082/v1 refused the connection \
             (nothing listens there), so the fallback is serving; start it, or point the dream \
             extractor URL at where it listens (`PSEUDOLIFE_DREAM_BASE_URL`, or the \
             Console's Extractor panel when its settings source is `config`).",
        ),
        (
            base("extractor_unreachable", "timeout", "timed out"),
            "Pseudolife-MCP: dreams stalled since <m> (extractor_unreachable): the extractor at \
             http://host.docker.internal:8082/v1 did not answer in time; check that it is running \
             and not stuck (its log shows what it is doing).",
        ),
        (
            base(
                "extractor_unreachable",
                "unresolved",
                "unreachable (gaierror)",
            ),
            "Pseudolife-MCP: dreams stalled since <m> (extractor_unreachable): the extractor at \
             http://host.docker.internal:8082/v1 has a host name that does not resolve from the \
             daemon; fix the host in the dream extractor URL (`PSEUDOLIFE_DREAM_BASE_URL`, or the \
             Console's Extractor panel when its settings source is `config`).",
        ),
        (
            {
                let mut r = base(
                    "served_by_fallback",
                    "cli_error",
                    "primary /health HTTP 503 (cli_error)",
                );
                r["detail"] =
                    serde_json::json!("claude -p rc=1: stderr: Credit balance is too low");
                r
            },
            "Pseudolife-MCP: dream primary extractor down since <m> (served_by_fallback): the CLI \
             behind the primary extractor at http://host.docker.internal:8082/v1 fails: \"claude \
             -p rc=1: stderr: Credit balance is too low\", so the fallback is serving; fix that on \
             the machine running the CLI shim (its log has the rest).",
        ),
        (
            {
                let mut r = base("extractor_error", "model_not_served", "HTTP 404");
                r["model"] = serde_json::json!("gpt-6.2-sol");
                r
            },
            "Pseudolife-MCP: dreams stalled since <m> (extractor_error): the extractor at \
             http://host.docker.internal:8082/v1 does not serve the model gpt-6.2-sol; set the \
             dream extractor model to one its /models lists (the Console's Dreamer card).",
        ),
        (
            base("extractor_error", "http_error", "HTTP 502"),
            "Pseudolife-MCP: dreams stalled since <m> (extractor_error): the extractor at \
             http://host.docker.internal:8082/v1 answers with an error (HTTP 502); its log has \
             the cause.",
        ),
        (
            base("extractor_error", "bad_reply", "JSONDecodeError"),
            "Pseudolife-MCP: dreams stalled since <m> (extractor_error): the extractor at \
             http://host.docker.internal:8082/v1 sent an answer that is not a chat-completion \
             reply (JSONDecodeError); check that the dream extractor URL is an OpenAI-compatible \
             /v1 endpoint (`PSEUDOLIFE_DREAM_BASE_URL`, or the \
             Console's Extractor panel when its settings source is `config`).",
        ),
        (
            base("extractor_error", "bad_output", "JSONDecodeError"),
            "Pseudolife-MCP: dreams stalled since <m> (extractor_error): the model behind the \
             extractor at http://host.docker.internal:8082/v1 answered, but not with the JSON a \
             dream asks for (JSONDecodeError); use a model that follows JSON instructions (the \
             Console's Dreamer card), and the daemon's log has the error.",
        ),
        (
            base(
                "served_by_fallback",
                "probe_refused",
                "primary /health HTTP 401",
            ),
            "Pseudolife-MCP: dream primary extractor down since <m> (served_by_fallback): the \
             primary extractor at http://host.docker.internal:8082/v1 refused the daemon's health \
             check (/health HTTP 401), which carries no API key, so the fallback is serving; if it \
             needs a key even for /health and /models, extraction may still work, and the \
             daemon's log shows whether the extract calls fail too.",
        ),
        (
            base("login_expired", "auth_refused", "HTTP 401"),
            "Pseudolife-MCP: dreams stalled since <m> (login_expired): the extractor at \
             http://host.docker.internal:8082/v1 refused the daemon's credentials (HTTP 401); \
             sign in the CLI it runs, or set the API key it expects in \
             `PSEUDOLIFE_DREAM_API_KEY` and recreate the daemon (keys are env-only).",
        ),
    ];
    for (record, want) in cases {
        assert_eq!(line_of(record.clone()), want, "{record}");
    }
}

/// A cause the daemon cannot tell is said to be unknown, with where to look.
#[test]
fn an_unknown_cause_is_said_to_be_unknown() {
    let overdue = serde_json::json!({"since": 1.0, "reason": "extractor_unreachable",
        "cause": "overdue", "consecutive_failures": 0,
        "last_error": "no dream succeeded while the backlog was due"});
    assert_eq!(
        line_of(overdue),
        "Pseudolife-MCP: dreams stalled since <m> (overdue): no dream has succeeded for 3 sweep \
         intervals while memories were waiting, and no pass recorded a cause, so the cause is \
         unknown; `memory_dream(action=\"status\")` shows whether the extractor answers, and the \
         daemon's log has each pass."
    );
    let unclassified = serde_json::json!({"since": 1.0, "reason": "extractor_error",
        "consecutive_failures": 2, "last_error": "OSError"});
    assert_eq!(
        line_of(unclassified),
        "Pseudolife-MCP: dreams stalled since <m> (extractor_error): the extractor failed \
         (OSError), a failure the daemon does not classify; `memory_dream(action=\"status\")` \
         shows whether it answers, and the daemon's log has the rest."
    );
}

/// The quoted upstream line is one line of bounded length with no home
/// path, secret or credential in it.
#[test]
fn a_quoted_upstream_line_is_cut_and_scrubbed() {
    let long = format!(
        "Error: cannot read /home/alice/.claude/settings.json (key sk-ant-api03-{}) for bob@example.com\nsecond line",
        "A1b2C3d4".repeat(8)
    );
    let mut record = signed_out_fallback();
    record["cause"] = serde_json::json!("cli_error");
    record["provider"] = Value::Null;
    record["detail"] = serde_json::json!(super::super::stall_text::safe_detail(&long).unwrap());
    let line = line_of(record);
    for leak in [
        "/home/alice",
        "sk-ant",
        "A1b2C3d4",
        "bob@example.com",
        "second line",
        "\n",
    ] {
        assert!(!line.contains(leak), "{leak} leaked: {line}");
    }
    assert!(line.contains("\"Error: cannot read <path>"), "{line}");
    let windows = super::super::stall_text::safe_detail(
        "failed: D:\\Profiles\\alice\\AppData\\x.json Authorization: Bearer abc.def-ghi token=s3cr3t",
    )
    .unwrap();
    for leak in ["alice", "abc.def-ghi", "s3cr3t"] {
        assert!(!windows.contains(leak), "{leak} leaked: {windows}");
    }
    let cut = super::super::stall_text::safe_detail(&"x".repeat(500)).unwrap();
    assert!(cut.chars().count() <= 121, "{cut}");
    assert_eq!(super::super::stall_text::safe_detail(" \n "), None);
    // A near miss: an ordinary short message is kept as written.
    assert_eq!(
        super::super::stall_text::safe_detail("API Error: 529 Overloaded").as_deref(),
        Some("API Error: 529 Overloaded")
    );
}

/// `/health` is unauthenticated: its line names the cause and the fix but
/// no URL, OS user, host or upstream text.
#[test]
fn the_public_line_carries_no_identifiers() {
    let mut record = signed_out_fallback();
    record["shim_host"] = serde_json::json!("gpu-box.example");
    let public = super::super::stall_text::public_stall_line_with(Some(&obj(&record)), |_| {
        "<m>".to_string()
    });
    assert_eq!(
        public,
        "Pseudolife-MCP: dream primary extractor down since <m> (served_by_fallback): the \
         Claude Code CLI is signed out on the machine running the CLI shim, so the fallback is \
         serving; sign it in there: run `claude auth login` (or `claude`, then `/login`); \
         `claude auth status` confirms it."
    );
    record["cause"] = serde_json::json!("cli_error");
    record["provider"] = Value::Null;
    record["detail"] = serde_json::json!("boom at /srv/x");
    let public = super::super::stall_text::public_stall_line_with(Some(&obj(&record)), |_| {
        "<m>".to_string()
    });
    for leak in ["host.docker.internal", "8082", "boom", "root", "gpu-box"] {
        assert!(!public.contains(leak), "{leak} leaked: {public}");
    }
}

/// A model id can be a file path (llama.cpp serves one): `/health`'s
/// unauthenticated line names the cause and the fix, never the model.
#[test]
fn the_public_line_never_names_the_model() {
    let record = serde_json::json!({"since": 1.0, "reason": "extractor_error",
        "cause": "model_not_served", "consecutive_failures": 2, "last_error": "HTTP 404",
        "model": "/home/alice/models/qwen.gguf"});
    let public = super::super::stall_text::public_stall_line_with(Some(&obj(&record)), |_| {
        "<m>".to_string()
    });
    assert!(public.contains("does not serve the model;"), "{public}");
    for leak in ["alice", "qwen.gguf"] {
        assert!(!public.contains(leak), "{leak} leaked: {public}");
    }
    // The private line still names it.
    assert!(line_of(record).contains("/home/alice/models/qwen.gguf"));
}

/// Values after a credential word, paths before a `:line:col` suffix or
/// holding a space, and bare `user@host` are all replaced.
#[test]
fn credentials_and_paths_in_upstream_lines_are_scrubbed() {
    let safe = |raw: &str| super::super::stall_text::safe_detail(raw).unwrap();
    for (raw, leaks) in [
        ("invalid token: abc123def456", &["abc123def456"][..]),
        (
            "header x-api-key: abcd1234efgh rejected",
            &["abcd1234efgh"][..],
        ),
        ("password: hunter2", &["hunter2"][..]),
        (
            "Error parsing /home/alice/.codex/auth.json:1:5: EOF",
            &["alice", ".codex"][..],
        ),
        (
            "cannot open /Users/Alice Smith/x.json now",
            &["Alice", "Smith", "x.json"][..],
        ),
        ("mail alice@corp bounced", &["alice@corp"][..]),
        ("Authorization: Bearer abc.def-ghi", &["abc.def-ghi"][..]),
    ] {
        let out = safe(raw);
        for leak in leaks {
            assert!(!out.contains(leak), "{leak} leaked from {raw:?}: {out}");
        }
    }
    // Near misses keep their words.
    assert_eq!(safe("cannot open file now"), "cannot open file now");
    assert_eq!(
        safe("Error parsing /etc/x.json: EOF now"),
        "Error parsing <path> EOF now"
    );
}

/// Writes what this code answers for every golden case to the file
/// `PL_STALL_GOLDEN_OUT` names, for a deliberate golden update (run with
/// `--ignored`, then patch the golden from it and review the diff).
#[test]
#[ignore]
fn dump_the_golden_answers() {
    let Ok(out) = std::env::var("PL_STALL_GOLDEN_OUT") else {
        return;
    };
    let g = golden();
    let mut sequences = serde_json::Map::new();
    for (name, steps) in g["sequences"].as_object().unwrap() {
        let mut t = StallTracker::default();
        let mut got_steps = Vec::new();
        for step in steps.as_array().unwrap() {
            let now = step["now"].as_f64().unwrap();
            let args = step["args"].as_array().unwrap();
            let got = match step["op"].as_str().unwrap() {
                "record" => {
                    let probe = args.get(2).filter(|p| !p.is_null()).map(|p| PrimaryProbe {
                        reason: p["reason"].as_str().unwrap().to_string(),
                        cause: p["cause"].as_str().unwrap_or("").to_string(),
                        error: p["error"].as_str().unwrap().to_string(),
                        detail: p.get("detail").and_then(Value::as_str).map(String::from),
                        url: p.get("url").and_then(Value::as_str).map(String::from),
                        fallback_resolves: p["fallback_resolves"].as_bool().unwrap(),
                        provider: p.get("provider").and_then(Value::as_str).map(String::from),
                        shim_user: p.get("shim_user").and_then(Value::as_str).map(String::from),
                        shim_host: p.get("shim_host").and_then(Value::as_str).map(String::from),
                    });
                    t.record_at(
                        &obj(&args[0]),
                        args[1].as_bool().unwrap(),
                        probe.as_ref(),
                        args.get(3).and_then(Value::as_str),
                        now,
                    );
                    Value::Null
                }
                "overdue" => {
                    t.check_overdue_at(
                        args[0].as_i64().unwrap(),
                        args[1].as_i64().unwrap(),
                        args[2].as_bool().unwrap(),
                        args[3].as_f64().unwrap(),
                        now,
                    );
                    Value::Null
                }
                "take" => match t.take_notice_at(args[0].as_f64().unwrap(), now) {
                    Some((kind, record)) => serde_json::json!([kind, record]),
                    None => Value::Null,
                },
                "mark" => {
                    t.mark_noticed_at(args[0].as_str().unwrap(), now);
                    Value::Null
                }
                other => panic!("unknown op {other}"),
            };
            let (stall, last_stall) = t.snapshot();
            got_steps.push(serde_json::json!({"got": got,
                "snapshot": {"stall": stall, "last_stall": last_stall}}));
        }
        sequences.insert(name.clone(), Value::Array(got_steps));
    }
    let texts: Vec<Value> = g["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            let offset = i32::try_from(case["offset"].as_i64().unwrap()).unwrap();
            serde_json::json!(stall_notice_text_with(
                case["kind"].as_str().unwrap(),
                &obj(&case["record"]),
                |ts| minute_at_offset(ts, offset),
            ))
        })
        .collect();
    let lines: Vec<Value> = g["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            let offset = i32::try_from(case["offset"].as_i64().unwrap()).unwrap();
            serde_json::json!(stall_line_with(
                Some(&obj(&case["record"])),
                case["where"].as_str(),
                |ts| minute_at_offset(ts, offset),
            ))
        })
        .collect();
    let dump = serde_json::json!({"sequences": sequences, "texts": texts, "lines": lines});
    std::fs::write(out, serde_json::to_string_pretty(&dump).unwrap()).unwrap();
}
