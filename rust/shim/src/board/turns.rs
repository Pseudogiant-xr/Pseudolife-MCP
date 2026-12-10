//! Turn order for T3 rings (spec `docs/specs/2026-12-09-board-wake-across-hosts.md`
//! §4.5): the shim's marker `<key>.t3`, and the hooks' `<key>.turn-seq` and
//! `<key>.turn-end`, which the shim relays to the daemon.
//!
//! The marker's three lines are what `plugin/hooks/stop-wake.sh` parses:
//! this process's attachment id (32 lower-case hex), the attachment
//! generation once an attach reply gave one (decimal, else empty), and
//! `admitted` when the row's T3 route is admitted (else empty). The
//! generation here is always the *attachment* generation (`generation` in an
//! attach reply), never the route's `host_generation`.

use super::state;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The largest counter the hooks write: twelve decimal digits.
const MAX_DIGITS: usize = 12;

/// What the marker holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub attachment: String,
    pub generation: Option<i64>,
    pub admitted: bool,
}

impl Marker {
    pub fn bytes(&self) -> Vec<u8> {
        format!(
            "{}\n{}\n{}\n",
            self.attachment,
            self.generation.map(|g| g.to_string()).unwrap_or_default(),
            if self.admitted { "admitted" } else { "" }
        )
        .into_bytes()
    }
}

/// The marker's path beside a digest (`<key>.txt` → `<key>.t3`).
pub fn marker_path(digest: &Path) -> PathBuf {
    digest.with_extension("t3")
}
pub fn sequence_path(digest: &Path) -> PathBuf {
    digest.with_extension("turn-seq")
}
pub fn end_path(digest: &Path) -> PathBuf {
    digest.with_extension("turn-end")
}

/// A 32-character lower-case hex id: the attachment ids this shim mints and
/// the only tag the hooks copy.
pub fn attachment_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn counter(line: &str) -> Option<i64> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    (!line.is_empty() && line.len() <= MAX_DIGITS && line.bytes().all(|b| b.is_ascii_digit()))
        .then(|| line.parse().ok())
        .flatten()
}

fn lines(path: &Path) -> Option<Vec<String>> {
    let bytes = state::read_marker(path, 512).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    Some(text.split('\n').map(str::to_owned).collect())
}

/// The attachment id a marker on disk holds, if it is well formed.
pub fn marker_attachment(path: &Path) -> Option<String> {
    let lines = lines(path)?;
    let id = lines.first()?.trim_end_matches('\r');
    attachment_id(id).then(|| id.to_owned())
}

/// The prompt hook's turn sequence, or `None` when it is missing or malformed.
pub fn read_sequence(path: &Path) -> Option<i64> {
    counter(lines(path)?.first()?)
}

/// A turn-end record as the Stop hook writes it (`stop-wake.sh`): the
/// sequence, the marker's attachment id and generation (both empty without a
/// marker), and `stop` or `failure`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnEnd {
    pub turn: i64,
    pub attachment: Option<String>,
    pub generation: Option<i64>,
    pub failure: bool,
}

impl TurnEnd {
    pub fn value(&self) -> Value {
        let mut m = Map::new();
        m.insert("turn".into(), json!(self.turn));
        if let Some(id) = &self.attachment {
            m.insert("attachment".into(), json!(id));
            if let Some(generation) = self.generation {
                m.insert("generation".into(), json!(generation));
            }
        }
        if self.failure {
            m.insert("failure".into(), json!(true));
        }
        Value::Object(m)
    }
}

/// Parse a turn-end record, refusing any shape the hook does not write, so a
/// junk file is never relayed. A generation without its attachment id is
/// no tag at all, as the hook reads the marker.
pub fn parse_end(text: &str) -> Option<TurnEnd> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    // Four lines and the final newline.
    if lines.len() != 5 || !lines[4].is_empty() {
        return None;
    }
    let turn = counter(lines[0])?;
    let attachment = match lines[1] {
        "" => None,
        id if attachment_id(id) => Some(id.to_owned()),
        _ => return None,
    };
    // Generations start at 1, as the daemon's `turn_end` checks: a record
    // it would refuse is malformed here, so it never blocks a beat.
    let generation = match lines[2] {
        "" => None,
        g => Some(counter(g).filter(|g| *g >= 1)?),
    };
    let failure = match lines[3] {
        "stop" => false,
        "failure" => true,
        _ => return None,
    };
    Some(TurnEnd {
        turn,
        generation: attachment.as_ref().and(generation),
        attachment,
        failure,
    })
}

pub fn read_end(path: &Path) -> Option<TurnEnd> {
    let bytes = state::read_marker(path, 512).ok()?;
    parse_end(std::str::from_utf8(&bytes).ok()?)
}

/// The values an attach, re-attach or heartbeat carries (§4.5, "At attach"
/// and "Relay"): `turn` and `turn_end`, each only when its file holds a
/// well-formed value.
pub fn report(digest: &Path) -> Map<String, Value> {
    let mut m = Map::new();
    if let Some(turn) = read_sequence(&sequence_path(digest)) {
        m.insert("turn".into(), json!(turn));
    }
    if let Some(end) = read_end(&end_path(digest)) {
        m.insert("turn_end".into(), end.value());
    }
    m
}

/// Whether the wake hook runs in this environment, by the test `hooks.json`
/// applies before it runs `stop-wake.sh`: whitespace removed and lower-cased,
/// `PSEUDOLIFE_AGENT_WAKE_HOOK` must not be `0`, `false`, `no` or `off`, and
/// `PSEUDOLIFE_AGENT_COORDINATION` must be empty or a yes. A shim whose hook
/// does not run sends `stand_down: false` (§4.1).
pub fn wake_hook_enabled(mut env: impl FnMut(&str) -> Option<String>) -> bool {
    let setting = |value: Option<String>| {
        value
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_lowercase()
    };
    let wake = setting(env("PSEUDOLIFE_AGENT_WAKE_HOOK"));
    let coordination = setting(env("PSEUDOLIFE_AGENT_COORDINATION"));
    !matches!(wake.as_str(), "0" | "false" | "no" | "off")
        && matches!(coordination.as_str(), "" | "1" | "true" | "yes" | "on")
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
