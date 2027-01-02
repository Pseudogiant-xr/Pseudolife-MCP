//! What the releases newer than this daemon change, for the Console's update
//! page. Contract: docs/dev/release-assets.md, "The texts of new releases".
//!
//! The texts come from outside and stay data: they live in memory only, no
//! log, tool, briefing or session notice carries them, and a reader shows
//! them as plain text.

use super::{
    MAX_RELEASE_BODY, ReleaseCheck, Snapshot, capped_json, compare_keys, github_get, plain_version,
    version_key,
};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::time::Duration;

/// One page of the list, and so the most texts that are kept. Its newest 20
/// releases were 472 KB on 2 January 2027, under `MAX_RELEASE_BODY`.
const RELEASES: usize = 20;
const GITHUB_RELEASES: &str =
    "https://api.github.com/repos/Pseudogiant-xr/Pseudolife-MCP/releases?per_page=20";
const MAX_TEXT: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// The list is asked for again for the same release only after this long,
/// however short the check's own interval is: GitHub allows 60 questions an
/// hour for each address, and a check every minute needs them all.
pub(super) const ASK_AGAIN_AFTER: Duration = Duration::from_secs(6 * 3600);

struct ReleaseText {
    version: String,
    published_at: Option<i64>,
    text: String,
    cut: bool,
}

/// The releases newer than the daemon, newest version first.
#[derive(Default)]
pub(super) struct Texts {
    releases: Vec<ReleaseText>,
    /// GitHub's list went back to the daemon's own version or an older one.
    reaches_running: bool,
}

pub(super) fn newer(version: &str, than: &str) -> bool {
    order(version, than) == Some(Ordering::Greater)
}

fn order(a: &str, b: &str) -> Option<Ordering> {
    Some(compare_keys(&version_key(a)?, &version_key(b)?))
}

pub(super) async fn fetch<F, Fut, E>(
    client: &reqwest::Client,
    running: &str,
    send: F,
) -> Option<Texts>
where
    F: FnOnce(reqwest::Request) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, E>>,
{
    let request = github_get(client, GITHUB_RELEASES, TIMEOUT)?;
    let response = send(request).await.ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    read(&capped_json(response, MAX_RELEASE_BODY).await?, running)
}

/// Nothing when the answer holds no newer release, so that an earlier good
/// answer is kept.
fn read(list: &Value, running: &str) -> Option<Texts> {
    let list = list.as_array()?;
    let list = &list[..list.len().min(RELEASES)];
    let published: Vec<(&str, &Value)> = list
        .iter()
        .filter_map(|data| Some((plain_version(data)?, data)))
        .collect();
    // The list runs by date, so its last entry says how far back it goes, as
    // long as versions come out in order.
    let reaches_running = list.len() < RELEASES
        || published
            .last()
            .is_some_and(|(oldest, _)| !newer(oldest, running));
    let mut releases: Vec<ReleaseText> = published
        .into_iter()
        .filter(|(version, _)| newer(version, running))
        .map(|(version, data)| {
            let (text, cut) = plain_text(data["body"].as_str().unwrap_or_default());
            ReleaseText {
                version: version.to_owned(),
                published_at: data["published_at"]
                    .as_str()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.timestamp()),
                text,
                cut,
            }
        })
        .collect();
    // By version, because a repair of an older line can come out later.
    releases.sort_by(|a, b| order(&b.version, &a.version).unwrap_or(Ordering::Equal));
    (!releases.is_empty()).then_some(Texts {
        releases,
        reaches_running,
    })
}

/// The text without control characters and without those that turn the
/// reading direction, and whether its end was cut off. Markup stays as
/// written: a page shows it as text.
fn plain_text(body: &str) -> (String, bool) {
    let mut text = String::new();
    for c in body.chars() {
        let dropped = (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if dropped {
            continue;
        }
        if text.len() + c.len_utf8() > MAX_TEXT {
            return (text, true);
        }
        text.push(c);
    }
    (text, false)
}

impl ReleaseCheck {
    /// The body of `GET /api/update`. `new_releases` holds the releases after
    /// the daemon's version up to the announced one, and never a later one
    /// that is not ready to install yet.
    pub fn update_view(&self, running: &str) -> Value {
        let Snapshot {
            enabled,
            latest_release,
            checked_at,
            ..
        } = self.snapshot();
        let texts = self.texts.read().expect("release texts");
        let announced = latest_release.as_deref();
        let new: Vec<&ReleaseText> = texts
            .releases
            .iter()
            .filter(|r| announced.is_some_and(|latest| !newer(&r.version, latest)))
            .collect();
        let complete = announced.is_some_and(|latest| {
            !newer(latest, running)
                || (texts.reaches_running
                    && new
                        .first()
                        .is_some_and(|r| order(&r.version, latest) == Some(Ordering::Equal)))
        });
        json!({
            "version": running,
            "check_releases": enabled,
            "latest_release": latest_release,
            "checked_at": checked_at,
            "new_releases": new.iter().map(|r| json!({
                "version": r.version,
                "published_at": r.published_at,
                "text": r.text,
                "text_cut": r.cut,
            })).collect::<Vec<_>>(),
            "new_releases_complete": complete,
        })
    }
}

#[cfg(test)]
#[path = "texts_tests.rs"]
mod tests;
