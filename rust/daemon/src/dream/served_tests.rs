use super::*;

pub(in crate::dream) fn listing(ids: &[&str], notes: Option<Value>) -> Vec<u8> {
    let entry = |id: &&str| json!({"id": id, "object": "model"});
    let data: Vec<Value> = ids.iter().map(entry).collect();
    let mut answer = json!({"object": "list", "data": data});
    if let Some(notes) = notes {
        answer["model_notes"] = notes;
    }
    answer.to_string().into_bytes()
}

fn read(body: &[u8]) -> Served {
    Served::read(body).unwrap()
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
    let served = read(&shim_0_31("gpt-5.6-terra"));
    // Any name that is not of its own family is answered with its launch
    // model, a Claude override left from before a switch included.
    for alias in ["extractor", "bench", "judge", "claude-opus-5-5", "qwen", ""] {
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
    let served = read(&shim_0_31("gpt-6.1-sol"));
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
    ] {
        let served = read(body);
        for model in ["extractor", "gpt-5.6-terra", "gpt-5.6-sol", "claude-opus-5"] {
            assert_eq!(asked(&served, model), None, "{model}");
            assert_eq!(served.note(model), None);
        }
        assert!(!served.launch_retired());
    }
    // What has no `data` array is no list, so it settles nothing.
    for body in [
        b"<html>".as_slice(),
        b"[]",
        b"{}",
        br#"{"error": "upstream starting"}"#,
        br#"{"data": [], "error": "upstream starting"}"#,
        br#"{"data": [], "error": {}}"#,
        br#"{"data": [], "error": ""}"#,
        br#"{"data": [], "error": null}"#,
        br#"{"data": "extractor bench gpt-5.6-terra"}"#,
        br#"{"data": null}"#,
    ] {
        assert!(Served::read(body).is_none());
    }
    let first = read(&own_server).first;
    assert_eq!(first.as_deref(), Some("gpt-5.6-terra"));
}

/// A gateway may name its own models `extractor` and `bench`: only the exact
/// list of a released shim is one, not a catalogue that holds its names.
#[test]
fn a_catalogue_with_a_shim_s_names_is_no_shim() {
    let shim = shim_0_31("gpt-5.6-terra");
    let list = || serde_json::from_slice::<Value>(&shim).unwrap();
    assert!(read(&shim).launch_retired());
    let mut owned = list();
    owned["data"][0]["owned_by"] = json!("us");
    let mut paged = list();
    paged["has_more"] = json!(false);
    let mut kind = list();
    kind["data"][3]["object"] = json!("alias");
    let mut number = list();
    number["data"][3]["id"] = json!(7);
    let bare = json!({"data": list()["data"]});
    let mut order = list();
    order["data"].as_array_mut().unwrap().rotate_right(1);
    for other in [owned, paged, kind, number, bare, order] {
        let served = read(other.to_string().as_bytes());
        assert!(!served.launch_retired(), "{other}");
        for model in ["extractor", "gpt-5.6-terra", "gpt-5.6-sol", "qwen"] {
            assert_eq!(asked(&served, model), None, "{other}");
        }
    }
}

#[test]
fn a_shim_s_own_note_is_passed_on() {
    let served = read(&listing(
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

/// What is remembered says when to look, and an unclear answer or a late one
/// never replaces what a list said.
#[test]
fn a_remembered_list_only_says_when_to_ask() {
    let url = "http://127.0.0.1:9/w266-remember/v1";
    let ttl = Duration::from_secs(300);
    let old = read(&shim_0_31("gpt-5.6-terra"));
    let other = Served::default();
    let start = Instant::now();
    let later = |n: u64| start + Duration::from_millis(n);
    let asks = |model: &str| ask_first(url, model);
    // Nothing known: only the names a shim is set up with give a reason.
    assert!(known(url).is_none() && asks("extractor") && asks("gpt-5.6-sol"));
    assert!(!asks("qwen") && !asks("gpt-6.1-terra"));
    // An older shim, with or without the URL's last slash: every name it
    // would answer with its launch model.
    remember(&format!("{url}/"), Some(old.clone()), later(1), ttl);
    assert!(known(url).unwrap().launch_retired() && asks("qwen"));
    assert!(!asks("gpt-6.1-terra"));
    // An unclear answer is no list, and leaves the reason to ask.
    assert!(remember(url, None, later(2), ttl).is_none());
    assert!(!known(url).unwrap().launch_retired() && asks("qwen"));
    // Another server said so: no more asking while that is fresh.
    remember(url, Some(other.clone()), later(4), ttl);
    assert!(!asks("qwen") && !asks("extractor"));
    // A read that began before it and ends after it changes nothing, and
    // the call that made it goes by the later answer.
    let stands = remember(url, Some(old.clone()), later(3), ttl).unwrap();
    assert!(!stands.launch_retired() && !asks("extractor"));
    remember(url, None, later(5), ttl);
    assert!(remember(url, Some(old), later(4), ttl).is_none());
    remember(url, Some(other), later(6), Duration::ZERO);
    assert!(known(url).is_none() && asks("extractor") && !asks("qwen"));
}
