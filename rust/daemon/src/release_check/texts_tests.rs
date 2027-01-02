//! No test opens a socket: the transport, and where time matters the clock,
//! is the test's own.

use super::super::github_tests::response;
use super::super::{FetchResult, update_notice};
use super::*;
use crate::http::tests::{authed_request, mcp_refusal_app};
use std::cell::{Cell, RefCell};
use tokio::sync::watch;

fn release(version: &str, day: u32, body: &str) -> Value {
    json!({
        "tag_name": format!("v{version}"), "draft": false, "prerelease": false,
        "published_at": format!("2026-12-{day:02}T04:45:54Z"), "body": body, "assets": [],
    })
}

async fn answer(status: u16, body: &str, running: &str) -> Option<Texts> {
    fetch(
        &crate::http_client::builder().build().unwrap(),
        running,
        |_| async { Ok::<_, ()>(response(status, &[], body)) },
    )
    .await
}

async fn held(list: &[Value], running: &str, latest: &str) -> Value {
    let check = ReleaseCheck::default();
    check.record(Some(latest.into()), 100.0);
    if let Some(texts) = answer(200, &json!(list).to_string(), running).await {
        *check.texts.write().unwrap() = texts;
    }
    check.update_view(running)
}

fn versions(view: &Value) -> Vec<&str> {
    let new = view["new_releases"].as_array().unwrap();
    new.iter().map(|r| r["version"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn several_new_releases_come_by_version_and_not_by_date() {
    let list = [
        release("0.34.1", 31, "repair of the older line"),
        release("0.36.0", 30, "## What changes in 0.36.0"),
        release("0.35.0", 20, "second"),
        release("0.34.0", 10, "the daemon's own"),
        release("0.33.0", 5, "older"),
    ];
    let view = held(&list, "0.34.0", "0.36.0").await;
    assert_eq!(versions(&view), ["0.36.0", "0.35.0", "0.34.1"]);
    assert_eq!(
        view["new_releases"][0],
        json!({"version": "0.36.0", "published_at": 1798605954,
               "text": "## What changes in 0.36.0", "text_cut": false})
    );
    assert_eq!(view["new_releases_complete"], true);
    assert_eq!(view["version"], "0.34.0");
    assert_eq!(view["latest_release"], "0.36.0");
    assert_eq!(view["checked_at"], 100.0);
    // 0.9 is older than 0.10, and a daemon that is up to date misses nothing.
    let list = [release("0.9.0", 9, "nine"), release("0.10.0", 8, "ten")];
    let view = held(&list, "0.8.0", "0.10.0").await;
    assert_eq!(versions(&view), ["0.10.0", "0.9.0"]);
    let view = held(&list, "0.10.0", "0.10.0").await;
    assert_eq!(
        (versions(&view).len(), &view["new_releases_complete"]),
        (0, &json!(true))
    );
}

#[tokio::test]
async fn prereleases_drafts_and_what_is_not_ready_yet_are_left_out() {
    let mut draft = release("0.35.3", 29, "draft");
    draft["draft"] = json!(true);
    let mut prerelease = release("0.35.2", 28, "prerelease");
    prerelease["prerelease"] = json!(true);
    let list = [
        release("0.36.0", 30, "published, its files are still going up"),
        draft,
        prerelease,
        release("0.36.0-rc1", 27, "no plain version"),
        json!("not a release"),
        release("0.35.0", 26, "the announced one"),
        release("0.34.0", 10, "the daemon's own"),
    ];
    let view = held(&list, "0.34.0", "0.35.0").await;
    assert_eq!(versions(&view), ["0.35.0"]);
    assert_eq!(view["new_releases_complete"], true);
    // Nothing was announced yet: no text says so in its place.
    let check = ReleaseCheck::default();
    *check.texts.write().unwrap() = answer(200, &json!(list).to_string(), "0.34.0")
        .await
        .unwrap();
    let view = check.update_view("0.34.0");
    assert_eq!(
        (versions(&view).len(), &view["new_releases_complete"]),
        (0, &json!(false))
    );
}

#[tokio::test]
async fn a_list_that_does_not_reach_the_daemons_version_says_so() {
    let list: Vec<Value> = (0..20)
        .map(|n| release(&format!("0.{}.0", 40 - n), 28 - n, "text"))
        .collect();
    let view = held(&list, "0.20.0", "0.40.0").await;
    assert_eq!(versions(&view).len(), 20);
    assert_eq!(view["new_releases_complete"], false);
    // The near misses: the same full page reaches 0.21.0, and a version that
    // was never published lies between two that were.
    for running in ["0.21.0", "0.21.5"] {
        let view = held(&list, running, "0.40.0").await;
        assert_eq!(versions(&view).len(), 19);
        assert_eq!(view["new_releases_complete"], true, "{running}");
    }
    // GitHub's list is behind its own newest release.
    let view = held(&list, "0.38.0", "0.41.0").await;
    assert_eq!(versions(&view), ["0.40.0", "0.39.0"]);
    assert_eq!(view["new_releases_complete"], false);
    // More than was asked for is not kept.
    let mut longer = list.clone();
    longer.push(release("0.20.0", 1, "one too many"));
    let view = held(&longer, "0.19.0", "0.40.0").await;
    assert_eq!(versions(&view).len(), 20);
    assert_eq!(view["new_releases_complete"], false);
}

#[tokio::test]
async fn a_text_over_64_kib_is_cut_between_characters_and_says_so() {
    for (body, length, cut) in [
        ("x".repeat(MAX_TEXT), MAX_TEXT, false),
        ("x".repeat(MAX_TEXT + 1), MAX_TEXT, true),
        (format!("x{}", "é".repeat(MAX_TEXT / 2)), MAX_TEXT - 1, true),
    ] {
        let view = held(&[release("0.36.0", 30, &body)], "0.35.0", "0.36.0").await;
        let new = &view["new_releases"][0];
        assert_eq!(new["text"].as_str().unwrap().len(), length);
        assert!(body.starts_with(new["text"].as_str().unwrap()));
        assert_eq!(new["text_cut"], cut);
    }
}

#[tokio::test]
async fn a_release_without_a_text_or_a_date_is_still_listed() {
    let mut bare = release("0.36.0", 30, "");
    bare["body"] = Value::Null;
    bare["published_at"] = json!("yesterday");
    let view = held(&[bare], "0.35.0", "0.36.0").await;
    assert_eq!(
        view["new_releases"],
        json!([{"version": "0.36.0", "published_at": null, "text": "", "text_cut": false}])
    );
    // No heading, and no line break either, is a text like any other.
    let view = held(&[release("0.36.0", 30, "only words")], "0.35.0", "0.36.0").await;
    assert_eq!(view["new_releases"][0]["text"], "only words");
}

#[tokio::test]
async fn a_signed_in_reader_gets_hostile_markup_as_the_same_text() {
    let markup = "<script>alert(1)</script>\n<img src=x onerror=\"alert(2)\">\n\
                  [here](javascript:alert(3)) </textarea>&lt;\t`x`";
    let body = format!("{markup}\u{0}\u{1b}[31m\r\n\u{202e}txt.exe\u{2066}\u{200f}");
    let app = mcp_refusal_app();
    // The fixture's daemon carries this build's version.
    let check = &app.service.release_check;
    check.record(Some("9999.0.0".into()), 100.0);
    let list = json!([release("9999.0.0", 30, &body)]).to_string();
    *check.texts.write().unwrap() = answer(200, &list, "0.1.0").await.unwrap();
    let get = async |request| {
        let response = crate::http::handle(axum::extract::State(app.clone()), request).await;
        let (head, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (head, String::from_utf8(bytes.to_vec()).unwrap())
    };
    let (head, body) = get(authed_request("GET", "/api/update", None)).await;
    assert_eq!(head.status, 200);
    assert_eq!(
        head.headers["content-type"],
        "application/json; charset=utf-8"
    );
    assert_eq!(head.headers["x-content-type-options"], "nosniff");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        view["new_releases"][0]["text"],
        format!("{markup}[31m\ntxt.exe")
    );
    assert_eq!(view["new_releases_complete"], true);

    let without_login = axum::http::Request::get("/api/update");
    let (head, body) = get(without_login.body(axum::body::Body::empty()).unwrap()).await;
    assert_eq!(head.status, 401);
    assert!(!body.contains("script"));
    // `/health` needs no login and agents read it: no text there.
    let health = axum::http::Request::get("/health");
    let (_, body) = get(health.body(axum::body::Body::empty()).unwrap()).await;
    assert!(body.contains("9999.0.0") && !body.contains("script"));
}

#[tokio::test]
async fn an_answer_that_cannot_be_used_keeps_the_texts_of_the_last_one() {
    let good = json!([release("0.36.0", 30, "good")]).to_string();
    assert!(answer(200, &good, "0.35.0").await.is_some());
    // Exactly at the limit it is still read.
    let padded = |total: usize| format!("{good}{}", " ".repeat(total - good.len()));
    assert!(
        answer(200, &padded(MAX_RELEASE_BODY), "0.35.0")
            .await
            .is_some()
    );
    for (status, body) in [
        (200, padded(MAX_RELEASE_BODY + 1)),
        (200, padded(2 * 1024 * 1024)),
        (200, good[..good.len() - 1].to_owned()),
        (200, "{}".into()),
        (200, "[]".into()),
        (200, "<html>".into()),
        (302, good.clone()),
        (403, good.clone()),
        (429, good.clone()),
        (500, good.clone()),
    ] {
        let length = body.len();
        assert!(
            answer(status, &body, "0.35.0").await.is_none(),
            "{status} {length}"
        );
    }
    let client = crate::http_client::builder().build().unwrap();
    let offline = fetch(&client, "0.35.0", |_| async {
        Err::<reqwest::Response, _>(())
    });
    assert!(offline.await.is_none());
}

#[tokio::test]
async fn the_list_is_asked_for_without_a_login() {
    fetch(
        &crate::http_client::builder().build().unwrap(),
        "0.35.0",
        |request| async move {
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(request.url().as_str(), GITHUB_RELEASES);
            assert!(GITHUB_RELEASES.ends_with(&format!("per_page={RELEASES}")));
            assert!(request.body().is_none());
            assert_eq!(request.timeout(), Some(&TIMEOUT));
            let mut names: Vec<_> = request.headers().keys().map(|k| k.as_str()).collect();
            names.sort_unstable();
            assert_eq!(names, ["accept", "user-agent"]);
            assert_eq!(request.headers()["user-agent"], "pseudolife-daemon");
            Err::<reqwest::Response, _>(())
        },
    )
    .await;
}

fn found(version: &str) -> FetchResult {
    FetchResult {
        latest: Some(version.into()),
        normal_schedule: true,
        ..FetchResult::default()
    }
}

/// Runs the check for `seconds` of the paused clock. `latest` and `texts`
/// answer by the number of the question; the result is when, in seconds
/// after the start, the texts were asked for.
async fn run(
    check: &ReleaseCheck,
    interval: f64,
    seconds: u64,
    latest: impl Fn(usize) -> FetchResult,
    texts: impl Fn(usize) -> Option<Texts>,
) -> (usize, Vec<u64>) {
    let (_stop, receiver) = watch::channel(false);
    let started = tokio::time::Instant::now();
    let (checks, asked) = (Cell::new(0), RefCell::new(Vec::new()));
    let work = check.run_with_fetch(
        interval,
        receiver,
        "0.34.0",
        || {
            checks.set(checks.get() + 1);
            std::future::ready(latest(checks.get()))
        },
        || {
            asked.borrow_mut().push(started.elapsed().as_secs());
            std::future::ready(texts(asked.borrow().len()))
        },
    );
    let _ = tokio::time::timeout(Duration::from_secs(seconds), work).await;
    (checks.get(), asked.into_inner())
}

fn texts_of(version: &str) -> Option<Texts> {
    read(&json!([release(version, 30, version)]), "0.34.0")
}

#[tokio::test(start_paused = true)]
async fn texts_are_asked_for_only_for_a_newer_release_and_every_six_hours_at_most() {
    const DAY: u64 = 24 * 3600;
    let quiet = ReleaseCheck::default();
    for result in [
        |_| found("0.34.0"),
        |_| found("0.33.0"),
        |_| FetchResult::default(),
    ] {
        let (checks, asked) = run(&quiet, 3600.0, DAY, result, |_| None).await;
        assert!(checks >= 24 && asked.is_empty(), "{checks} {asked:?}");
    }
    // Each minute at the shortest interval; the same when the texts fail.
    for texts in [|_| texts_of("0.35.0"), |_| None] {
        let (checks, asked) = run(&quiet, 60.0, DAY - 1, |_| found("0.35.0"), texts).await;
        assert_eq!(checks, 1440);
        assert_eq!(asked, [0, 6 * 3600, 12 * 3600, 18 * 3600]);
    }
    let (_, asked) = run(&quiet, 21600.0, DAY - 1, |_| found("0.35.0"), |_| None).await;
    assert_eq!(asked, [0, 6 * 3600, 12 * 3600, 18 * 3600]);
    // A release that comes out in between does not wait for its text.
    let latest = |n| found(if n < 3 { "0.35.0" } else { "0.36.0" });
    let (_, asked) = run(&quiet, 3600.0, 5 * 3600, latest, |_| None).await;
    assert_eq!(asked, [0, 2 * 3600]);
}

/// A release that is withdrawn brings the one before it back: its texts were
/// asked for less than six hours ago, and that still counts.
#[tokio::test(start_paused = true)]
async fn a_withdrawn_release_does_not_restart_the_pause_of_the_one_before() {
    let check = ReleaseCheck::default();
    let latest = |n| found(if n == 2 { "0.36.0" } else { "0.35.0" });
    let (_, asked) = run(&check, 3600.0, 7 * 3600 - 1, latest, |_| None).await;
    assert_eq!(asked, [0, 3600, 6 * 3600]);
}

/// The questions that GitHub still allows this address are kept for the
/// release itself, and for an update that somebody starts.
#[tokio::test(start_paused = true)]
async fn the_last_questions_of_the_hour_are_not_spent_on_texts() {
    let client = crate::http_client::builder().build().unwrap();
    let mut release = release("0.35.0", 30, "");
    release["assets"] = json!([]);
    for (left, few) in [
        (Some("0"), true),
        (Some("9"), true),
        (Some("10"), false),
        (Some("59"), false),
        (Some("many"), false),
        (None, false),
    ] {
        let headers: Vec<_> = left
            .map(|n| ("x-ratelimit-remaining", n))
            .into_iter()
            .collect();
        let result = super::super::fetch_latest(&client, |_| async {
            Ok::<_, ()>(response(200, &headers, &release.to_string()))
        })
        .await;
        assert_eq!(result.few_questions_left, few, "{left:?}");
    }
    let latest = |n| FetchResult {
        few_questions_left: n < 3,
        ..found("0.35.0")
    };
    let check = ReleaseCheck::default();
    let (_, asked) = run(&check, 3600.0, 5 * 3600, latest, |_| None).await;
    assert_eq!(asked, [2 * 3600]);
    assert_eq!(check.snapshot().latest_release.as_deref(), Some("0.35.0"));
}

#[tokio::test(start_paused = true)]
async fn a_slow_list_does_not_move_the_next_check() {
    let check = ReleaseCheck::default();
    let (_stop, receiver) = watch::channel(false);
    let started = tokio::time::Instant::now();
    let checks = RefCell::new(Vec::new());
    let work = check.run_with_fetch(
        60.0,
        receiver,
        "0.34.0",
        || {
            checks.borrow_mut().push(started.elapsed().as_secs());
            std::future::ready(found("0.35.0"))
        },
        || async {
            tokio::time::sleep(TIMEOUT).await;
            None
        },
    );
    let _ = tokio::time::timeout(Duration::from_secs(150), work).await;
    assert_eq!(checks.into_inner(), [0, 60, 120]);
}

#[tokio::test(start_paused = true)]
async fn texts_that_fail_change_nothing_about_the_announced_release() {
    let check = ReleaseCheck::default();
    let latest = |n| found(if n == 1 { "0.35.0" } else { "0.36.0" });
    let texts = |n| if n == 1 { texts_of("0.35.0") } else { None };
    run(&check, 21600.0, 7 * 3600, latest, texts).await;
    let known = check.snapshot();
    assert_eq!(known.latest_release.as_deref(), Some("0.36.0"));
    assert_eq!(known.failed_at, 0.0);
    assert!(!update_notice("0.34.0", known.latest_release.as_deref(), None, "pl").is_empty());
    let view = check.update_view("0.34.0");
    assert_eq!(versions(&view), ["0.35.0"]);
    assert_eq!(view["new_releases_complete"], false);
}

#[tokio::test]
async fn the_release_is_announced_before_its_text_arrives_and_shutdown_ends_the_wait() {
    use futures::FutureExt;
    let check = ReleaseCheck::default();
    let (stop, receiver) = watch::channel(false);
    let work = check.run_with_fetch(
        21600.0,
        receiver,
        "0.34.0",
        || std::future::ready(found("0.35.0")),
        std::future::pending::<Option<Texts>>,
    );
    tokio::pin!(work);
    assert!(futures::poll!(&mut work).is_pending());
    assert_eq!(check.snapshot().latest_release.as_deref(), Some("0.35.0"));
    assert_eq!(check.update_view("0.34.0")["new_releases_complete"], false);
    stop.send(true).unwrap();
    assert!(work.now_or_never().is_some());
}

#[tokio::test]
async fn a_check_that_is_switched_off_says_so() {
    let view = ReleaseCheck::default().update_view("0.34.0");
    assert_eq!(
        view,
        json!({"version": "0.34.0", "check_releases": false, "latest_release": null,
               "checked_at": 0.0, "new_releases": [], "new_releases_complete": false})
    );
}
