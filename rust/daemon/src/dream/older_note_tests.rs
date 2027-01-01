//! A dream reads a note after somebody corrected what the note says (#2842):
//! the correction stays when it was said after the note was saved, and a
//! newer note still updates it. Each case stands beside its near miss.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank with
//! the offline embedder.

use super::*;

/// The live values of a slot, sorted, resident and saved: `(value, status)`,
/// or `(value, "member")` for an entry of a list.
async fn live(ready: &Ready, attribute: &str) -> Vec<(String, String)> {
    let short = |rows: Vec<Live>| -> Vec<(String, String)> {
        rows.into_iter()
            .map(|(v, status, kind, ..)| (v, if kind == "member" { kind } else { status }))
            .collect()
    };
    let now = short(resident(ready, "Team", attribute));
    assert_eq!(
        now,
        short(stored(ready, "Team", attribute).await),
        "{attribute}"
    );
    now
}

fn want(values: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut want: Vec<_> = values
        .iter()
        .map(|(v, s)| (v.to_string(), s.to_string()))
        .collect();
    want.sort();
    want
}

async fn entry(app: &crate::http::App, how: &str, attribute: &str, member: &str) {
    let args = json!({"entity": "Team", "attribute": attribute, "member": member});
    let got = tool(app, how, args).await;
    assert!(got.get("error").is_none(), "{got}");
}

/// The note for each slot, saved in this order.
const NOTES: [&str; 8] = [
    "The standup of the team starts at nine every morning.",
    "The room of the team is Everest on the third floor.",
    "The tools of the team include Jenkins for the builds.",
    "The guests of the team no longer include Robin this year.",
    "The color of the team is green on every poster.",
    "The lead of the team is Alex since the spring.",
    "The mascot of the team is an otter.",
    "The port of the team is 9090 behind the proxy.",
];

/// What somebody does to the slots: each time the opposite of its note, but
/// for the mascot, where they say the same and the note's reader makes a list.
/// The agent's port parks behind the user's.
async fn corrections(app: &crate::http::App) {
    fact(app, "Team", "standup", "ten", None).await;
    fact(app, "Team", "room", "Denali", Some("user")).await;
    entry(app, "memory_set_remove", "tools", "Jenkins").await;
    entry(app, "memory_set_add", "guests", "Robin").await;
    fact(app, "Team", "color", "red", None).await;
    fact(app, "Team", "lead", "Kim", None).await;
    fact(app, "Team", "mascot", "otter", None).await;
    fact(app, "Team", "port", "9191", None).await;
}

fn claims() -> Vec<Cited> {
    vec![
        said("Team", "standup", "nine", 0.7, Some(0)),
        said("Team", "room", "Everest", 0.7, Some(1)),
        op("Team", "tools", "Jenkins", "add", 2),
        op("Team", "guests", "Robin", "remove", 3),
        op("Team", "color", "green", "add", 4),
        said("Team", "lead", "Alex", 0.7, Some(5)),
        op("Team", "mascot", "otter", "add", 6),
        said("Team", "port", "9090", 0.7, Some(7)),
    ]
}

async fn after_a_dream(corrected_last: bool) -> (Arc<Ready>, i64) {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for tool in ["Jenkins", "Forge"] {
        entry(&app, "memory_set_add", "tools", tool).await;
    }
    entry(&app, "memory_set_add", "guests", "Dana").await;
    // Said before every note; the lead is said again below.
    fact(&app, "Team", "lead", "Kim", None).await;
    fact(&app, "Team", "port", "8080", Some("user")).await;
    if !corrected_last {
        corrections(&app).await;
    }
    for text in NOTES {
        note(&svc, &ready, text, "claude").await;
    }
    if corrected_last {
        corrections(&app).await;
    }
    let run = pass_over(&svc, &ready, &NOTES, &claims(), &[]).await;
    (ready, run)
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_correction_made_after_the_note_stays() {
    let (ready, run) = after_a_dream(true).await;
    let mut got = Vec::new();
    for (attribute, left) in [
        ("standup", want(&[("ten", "current")])),
        ("room", want(&[("Denali", "current")])),
        ("tools", want(&[("Forge", "member")])),
        ("guests", want(&[("Dana", "member"), ("Robin", "member")])),
        ("color", want(&[("red", "current")])),
        ("lead", want(&[("Kim", "current")])),
        ("mascot", want(&[("otter", "current")])),
        ("port", want(&[("8080", "current"), ("9191", "contested")])),
    ] {
        let now = live(&ready, attribute).await;
        if now != left {
            got.push(format!("{attribute}: {now:?}, not {left:?}"));
        }
    }
    assert!(got.is_empty(), "{got:#?}");
    // An ignored claim leaves nothing to undo; the mascot's is a confirm.
    let journal = journal_rows(&ready, run).await;
    let journal: Vec<_> = journal
        .iter()
        .map(|(action, .., prev, _)| (action.as_str(), prev.as_deref()))
        .collect();
    assert_eq!(journal, [("confirmed", Some("otter"))]);
}

/// The near miss: the notes are the newer word.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_note_newer_than_the_correction_still_updates_it() {
    let (ready, _) = after_a_dream(false).await;
    let mut got = Vec::new();
    for (attribute, left) in [
        ("standup", want(&[("nine", "current")])),
        (
            "room",
            want(&[("Denali", "current"), ("Everest", "contested")]),
        ),
        ("tools", want(&[("Forge", "member"), ("Jenkins", "member")])),
        ("guests", want(&[("Dana", "member")])),
        ("color", want(&[("green", "member"), ("red", "member")])),
        // Said twice, so a dream's reading is not sure enough to replace it.
        ("lead", want(&[("Alex", "contested"), ("Kim", "current")])),
        ("mascot", want(&[("otter", "member")])),
        ("port", want(&[("8080", "current"), ("9090", "contested")])),
    ] {
        let now = live(&ready, attribute).await;
        if now != left {
            got.push(format!("{attribute}: {now:?}, not {left:?}"));
        }
    }
    assert!(got.is_empty(), "{got:#?}");
}

/// A low-trust value is parked, somebody corrects the fact, and a trusted
/// note that says the parked value is read: it is promoted only if it was
/// saved after the correction. Returns the slot after the dream.
async fn a_promotion(corrected_last: bool) -> Vec<(String, String)> {
    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let app = app(&svc);
    let [(low, claude), _, (trusted, by_tool)] = GATE_NOTES;
    fact(&app, "Team", "eviction", "FIFO", None).await;
    note(&svc, &ready, low, claude).await;
    let parks = [said("Team", "eviction", "LRU", 0.7, Some(0))];
    pass_over(&svc, &ready, &[low], &parks, &[]).await;
    if !corrected_last {
        fact(&app, "Team", "eviction", "ARC", None).await;
    }
    note(&svc, &ready, trusted, by_tool).await;
    if corrected_last {
        fact(&app, "Team", "eviction", "ARC", None).await;
    }
    pass_over(&svc, &ready, &[trusted], &parks, &[]).await;
    live(&ready, "eviction").await
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_older_note_promotes_no_parked_value_over_a_correction() {
    let left = want(&[("ARC", "current"), ("LRU", "contested")]);
    assert_eq!(a_promotion(true).await, left);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_newer_note_still_promotes_a_parked_value() {
    assert_eq!(a_promotion(false).await, want(&[("LRU", "current")]));
}

/// An agent parks the value a low-trust note had parked, and a dream promotes
/// it. That says it as of the dream's note: a note saved after that one, and
/// read by the next dream only, still updates it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_promotion_shuts_out_no_newer_note() {
    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let app = app(&svc);
    let [(low, claude), _, (trusted, by_tool)] = GATE_NOTES;
    let newer = "Confirmed: the cache eviction policy is ARC now.";
    fact(&app, "Team", "eviction", "FIFO", None).await;
    note(&svc, &ready, low, claude).await;
    let parks = [said("Team", "eviction", "LRU", 0.7, Some(0))];
    pass_over(&svc, &ready, &[low], &parks, &[]).await;
    let args = json!({"entity": "Team", "attribute": "eviction", "value": "LRU",
                      "confidence": 0.3});
    let out = tool(&app, "memory_fact_set", args).await;
    assert_eq!(out["action"], "contested", "{out}");
    for text in [trusted, newer] {
        note(&svc, &ready, text, by_tool).await;
    }
    pass_over(&svc, &ready, &[trusted], &parks, &[]).await;
    assert_eq!(live(&ready, "eviction").await, want(&[("LRU", "current")]));
    let updates = [said("Team", "eviction", "ARC", 0.9, Some(0))];
    pass_over(&svc, &ready, &[newer], &updates, &[]).await;
    assert_eq!(live(&ready, "eviction").await, want(&[("ARC", "current")]));
}

/// The notes wait while another dream confirms the correction, the history is
/// cleaned up and the daemon starts again: they are still the older word.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_correction_holds_over_a_restart_while_older_notes_wait() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for tool in ["Jenkins", "Forge"] {
        entry(&app, "memory_set_add", "tools", tool).await;
    }
    let (nine, jenkins) = (NOTES[0], NOTES[2]);
    let ten = "The standup of the team starts at ten from now on.";
    for text in [nine, jenkins, ten] {
        note(&svc, &ready, text, "claude").await;
    }
    fact(&app, "Team", "standup", "ten", None).await;
    entry(&app, "memory_set_remove", "tools", "Jenkins").await;
    let confirms = [said("Team", "standup", "ten", 0.7, Some(0))];
    pass_over(&svc, &ready, &[ten], &confirms, &[]).await;
    svc.compact_superseded(&ready, 0, 0.0).await;
    let dim = ready.embedder.embedding_dim();
    let started = crate::stores::cortex::hydrate(ready.storage.client(), dim).await;
    ready.cortex.write(|s| *s = started.unwrap());
    let claims = [
        said("Team", "standup", "nine", 0.9, Some(0)),
        op("Team", "tools", "Jenkins", "add", 1),
    ];
    pass_over(&svc, &ready, &[nine, jenkins], &claims, &[]).await;
    assert_eq!(live(&ready, "standup").await, want(&[("ten", "current")]));
    assert_eq!(live(&ready, "tools").await, want(&[("Forge", "member")]));
}
