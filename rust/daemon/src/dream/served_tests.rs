use super::*;

fn listing(ids: &[&str], notes: Option<Value>) -> Vec<u8> {
    let data: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
    let mut answer = json!({"object": "list", "data": data});
    if let Some(notes) = notes {
        answer["model_notes"] = notes;
    }
    answer.to_string().into_bytes()
}

/// What the 0.31.0 Codex shims, native and Python, list for a launch model.
pub(in crate::dream) fn shim_0_31(launch: &str) -> Vec<u8> {
    let mut ids = vec![launch];
    for id in [
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-6.1-sol",
        "extractor",
        "bench",
    ] {
        if id != launch {
            ids.push(id);
        }
    }
    listing(&ids, None)
}

fn asked(served: &Served, model: &str) -> Option<&'static str> {
    served.retired_for(model).map(|gone| gone.successor)
}

#[test]
fn an_older_codex_shim_is_asked_for_the_successor() {
    let served = Served::read(&shim_0_31("gpt-5.6-terra"));
    // Any name that is not of its own family is answered with its launch
    // model, a Claude override left from before a switch included.
    for alias in ["extractor", "bench", "judge", "claude-opus-5-5"] {
        assert_eq!(asked(&served, alias), Some("gpt-6.1-terra"), "{alias}");
    }
    assert_eq!(asked(&served, "gpt-5.6-terra"), Some("gpt-6.1-terra"));
    assert_eq!(asked(&served, "gpt-5.6-sol"), Some("gpt-6.2-sol"));
    // A live model it is asked for by name is served as named.
    for live in ["gpt-6.2-sol", "gpt-5.6-luna", "codex-auto-review"] {
        assert_eq!(asked(&served, live), None, "{live}");
    }
    assert!(served.launch_retired());
    // The two-vote check and the status read this as the alias' model: the
    // one that really answers, not the one the shim lists first.
    assert_eq!(served.first.as_deref(), Some("gpt-6.1-terra"));
    let note = served.note("extractor").unwrap();
    assert_eq!(
        note,
        "OpenAI's retirement date for gpt-5.6-terra in Codex is 23 December 2026, so the daemon asks this shim for gpt-6.1-terra in its place."
    );
    assert_eq!(served.note("gpt-6.2-sol"), None);
}

#[test]
fn an_older_shim_on_a_live_model_keeps_it_and_loses_only_the_retired_names() {
    let served = Served::read(&shim_0_31("gpt-6.1-sol"));
    assert_eq!(asked(&served, "extractor"), None);
    assert_eq!(asked(&served, "gpt-5.6-sol"), Some("gpt-6.2-sol"));
    assert!(!served.launch_retired());
    assert_eq!(served.first.as_deref(), Some("gpt-6.1-sol"));
}

/// Nobody else's model is renamed, also not one of the same name.
#[test]
fn only_an_older_codex_shim_is_asked_for_another_model() {
    let own_server = listing(&["gpt-5.6-terra", "gpt-5.6-sol"], None);
    let half_alike = listing(&["gpt-5.6-terra", "extractor"], None);
    let claude_shim = listing(&["claude-opus-5-5", "extractor", "bench"], None);
    let this_release = listing(
        &["gpt-6.1-terra", "gpt-5.6-terra", "extractor", "bench"],
        Some(json!({})),
    );
    for body in [
        own_server.as_slice(),
        &half_alike,
        &claude_shim,
        &this_release,
        br#"{"data": []}"#,
        br#"{"data": "extractor bench gpt-5.6-terra"}"#,
        b"<html>",
    ] {
        let served = Served::read(body);
        for model in ["extractor", "gpt-5.6-terra", "gpt-5.6-sol", "claude-opus-5"] {
            assert_eq!(asked(&served, model), None, "{model}");
            assert_eq!(served.note(model), None);
        }
        assert!(!served.launch_retired());
    }
    let first = Served::read(&own_server).first;
    assert_eq!(first.as_deref(), Some("gpt-5.6-terra"));
}

#[test]
fn a_shim_s_own_note_is_passed_on() {
    let served = Served::read(&listing(
        &["gpt-6.1-terra", "extractor", "bench"],
        Some(json!({"gpt-5.6-terra": "served by gpt-6.1-terra", "bench": 3})),
    ));
    assert_eq!(
        served.note("gpt-5.6-terra").unwrap(),
        "served by gpt-6.1-terra"
    );
    assert_eq!(served.note("bench"), None);
}

#[test]
fn only_the_aliases_and_the_retired_ids_are_looked_up() {
    for model in [
        "extractor",
        "bench",
        "judge",
        "gpt-5.6-terra",
        "gpt-5.6-sol",
    ] {
        assert!(may_be_retired(model), "{model}");
    }
    for model in [
        "gpt-6.1-terra",
        "gpt-4o",
        "codex-mini",
        "claude-opus-5-6",
        "qwen",
        "",
    ] {
        assert!(!may_be_retired(model), "{model}");
    }
}

#[test]
fn the_model_changes_and_the_rest_of_the_body_stays() {
    let body = crate::pyjson::dumps(&json!({
        "cache_prompt": true, "model": "extractor",
        "messages": [{"role": "user", "content": "caf\u{e9} \"model\": \"extractor\" \u{1f980}"}],
        "temperature": 0, "top_p": 0.1,
    }));
    let sent = with_model(&body, "gpt-6.1-terra").unwrap();
    let want = body.replacen(r#""model": "extractor""#, r#""model": "gpt-6.1-terra""#, 1);
    assert_eq!(sent, want);
    assert_eq!(with_model("[]", "gpt-6.1-terra"), None);
}

#[test]
fn a_read_nobody_answered_leaves_what_the_shim_said() {
    let url = "http://127.0.0.1:9/w266-keep/v1";
    let ttl = Duration::from_secs(300);
    let old = Served::read(&shim_0_31("gpt-5.6-terra"));
    assert!(known(url).is_none());
    // A URL is the same endpoint with and without its last slash.
    keep(&format!("{url}/"), Some(old), Instant::now(), ttl);
    assert!(known(url).unwrap().launch_retired());
    assert!(keep(url, None, Instant::now(), ttl).launch_retired());
    // An answer without a list replaces it.
    keep(url, Some(Served::default()), Instant::now(), ttl);
    assert!(!known(url).unwrap().launch_retired());
}
