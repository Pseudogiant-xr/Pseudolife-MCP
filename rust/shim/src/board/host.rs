//! Host identity (spec `docs/specs/2026-12-09-board-wake-across-hosts.md`
//! §4.2, phase 1): whether this shim serves T3 Code's own provider session,
//! the route it offers at attach, and the local route binding.
//!
//! Detection makes no network or T3 call. A route is offered only on
//! positive recognition; anything else sends no `host` or names why not.
//! Only variable names are tested for presence (a name is present when it
//! exists, whatever its value, even empty or not Unicode); the only values
//! read are the thread id, `CLAUDE_CODE_ENTRYPOINT` and the T3 environment
//! id file.

use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const THREAD_VARIABLE: &str = "T3CODE_THREAD_ID";
pub const ENTRYPOINT_VARIABLE: &str = "CLAUDE_CODE_ENTRYPOINT";
/// The entrypoint T3 Code gives the Claude Code it runs.
pub const T3_ENTRYPOINT: &str = "t3-code";
/// Names seen in a nested Claude session's shim and in no T3 provider
/// shim (Claude Code 2.1.339, Windows; spec Appendix A). Any one present
/// refuses `nested_session`. Exact names, never a prefix: a provider shim
/// has `CLAUDE_CODE_SESSION_ID` and `CLAUDE_CODE_MESSAGING_SOCKET`.
pub const NESTED_VARIABLES: [&str; 3] = [
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
];
/// T3's ACP bridge for Antigravity.
pub const ACP_VARIABLE: &str = "T3_ACP_MCP_ENDPOINT";
pub const MAX_ROUTE_ID: usize = 256;
/// The environment id file is a UUID and a newline; more is not one.
const ENV_ID_LIMIT: u64 = 1024;

/// What this shim offers at attach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detected {
    /// Not T3's own provider session: no `host` is sent.
    None,
    /// T3's own session, with no route to offer and why.
    Refused(&'static str),
    Route {
        thread_id: String,
        env: String,
    },
}

impl Detected {
    /// Attach's `host` parameter, or `None` to send none.
    pub fn parameter(&self) -> Option<Value> {
        match self {
            Self::None => None,
            Self::Refused(reason) => Some(json!({"kind": "t3", "refused": reason})),
            Self::Route { thread_id, env } => {
                Some(json!({"kind": "t3", "thread_id": thread_id, "env": env}))
            }
        }
    }
}

/// A T3 thread or environment id: 1 to 256 characters from
/// `[A-Za-z0-9:%._-]`, not starting with `-`, which the `t3` CLI would read
/// as an option. There is no list of shapes.
pub fn route_id(value: &str) -> bool {
    (1..=MAX_ROUTE_ID).contains(&value.len())
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":%._-".contains(&b))
}

/// The T3 environment id file: `<T3CODE_HOME or ~/.t3>/userdata/environment-id`
/// (the `t3` wrapper sets `T3CODE_HOME` to the T3 home, not its userdata).
pub fn environment_file(t3_home: Option<OsString>, home: &Path) -> PathBuf {
    t3_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".t3"))
        .join("userdata")
        .join("environment-id")
}

/// Read the environment id, or `None` when it is missing, too long or not a
/// route id. Surrounding ASCII whitespace (the file's newline) is trimmed.
pub fn read_environment_id(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(ENV_ID_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > ENV_ID_LIMIT {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?.trim_ascii();
    route_id(text).then(|| text.to_string())
}

/// Decide what this shim offers (§4.2). `lookup` reads the process
/// environment as `std::env::var_os` does; `codex` is a Codex-mode shim;
/// `shared` a shim serving several sessions, which is never one session's
/// provider shim; `environment_id` reads the T3 environment id.
pub fn detect(
    lookup: impl Fn(&str) -> Option<OsString>,
    codex: bool,
    shared: bool,
    environment_id: impl FnOnce() -> Option<String>,
) -> Detected {
    let Some(thread) = lookup(THREAD_VARIABLE) else {
        return Detected::None;
    };
    if shared {
        return Detected::None;
    }
    let entrypoint = lookup(ENTRYPOINT_VARIABLE);
    let claude = !codex && entrypoint.as_deref() == Some(std::ffi::OsStr::new(T3_ENTRYPOINT));
    let antigravity = !codex && entrypoint.is_none() && lookup(ACP_VARIABLE).is_some();
    if codex {
        // No proven Codex marker (§4.2): a T3 Codex row keeps its doorbell.
        return Detected::Refused("no_marker");
    }
    if !claude && !antigravity {
        // A Claude CLI started from a T3 thread's shell (entrypoint `cli`)
        // and every other client: not T3's session, so no host at all.
        return Detected::None;
    }
    if claude && NESTED_VARIABLES.iter().any(|name| lookup(name).is_some()) {
        return Detected::Refused("nested_session");
    }
    let Some(thread_id) = thread.to_str().filter(|id| route_id(id)) else {
        return Detected::Refused("thread_id_shape");
    };
    let Some(env) = environment_id() else {
        return Detected::Refused("no_env_id");
    };
    Detected::Route {
        thread_id: thread_id.to_string(),
        env,
    }
}

/// The folder every bank's route bindings live under:
/// `<home>/.pseudolife-mcp/t3-routes`, the per-user Pseudolife home the
/// plugin's hooks already use, whatever the provider.
pub fn bindings_root(home: &Path) -> PathBuf {
    home.join(".pseudolife-mcp").join("t3-routes")
}

fn bank_id(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|u| u.hyphenated().to_string() == value)
}

fn agent_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// One route binding: `<root>/<bank id>/<agent id>`, keyed by bank so two
/// daemons' agent ids never collide. `None` unless both ids have their
/// exact shapes, so no path is built from an unchecked value.
pub fn binding_path(root: &Path, bank: &str, agent: &str) -> Option<PathBuf> {
    (bank_id(bank) && agent_id(agent)).then(|| root.join(bank).join(agent))
}

/// The binding's bytes: the agent id, thread id, environment id and the
/// route's generation.
pub fn binding_bytes(agent: &str, thread_id: &str, env: &str, generation: i64) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&json!({
        "version": 1,
        "agent_id": agent,
        "thread_id": thread_id,
        "env": env,
        "generation": generation,
    }))
    .expect("a JSON object");
    bytes.push(b'\n');
    bytes
}

/// Write a binding under the native client's private-path rule: an
/// owner-only folder and an owner-only file replaced atomically.
pub fn write_binding(path: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    let folder = path.parent().ok_or("invalid_state")?;
    super::state::private_dir(folder)?;
    if super::state::exists(path)
        && super::state::read(path, 4096).is_ok_and(|existing| existing == bytes)
    {
        return Ok(());
    }
    super::state::atomic_write(path, bytes, None)
}

/// A route binding as written: the agent id, thread id, environment id and
/// the route's generation (`host_generation`, never an attachment
/// generation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub agent_id: String,
    pub thread_id: String,
    pub env: String,
    pub generation: i64,
}

/// Parse a binding file's bytes, refusing every shape [`binding_bytes`]
/// does not write: a reader acts only on what it positively recognises
/// (§4.10).
pub fn parse_binding(bytes: &[u8]) -> Option<Binding> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let map = value.as_object()?;
    if map.len() != 5 || map.get("version") != Some(&json!(1)) {
        return None;
    }
    let text = |key: &str| map.get(key).and_then(Value::as_str);
    let binding = Binding {
        agent_id: text("agent_id").filter(|id| agent_id(id))?.to_string(),
        thread_id: text("thread_id").filter(|id| route_id(id))?.to_string(),
        env: text("env").filter(|id| route_id(id))?.to_string(),
        generation: map
            .get("generation")
            .and_then(Value::as_i64)
            .filter(|g| *g >= 1)?,
    };
    (binding_bytes(
        &binding.agent_id,
        &binding.thread_id,
        &binding.env,
        binding.generation,
    ) == bytes)
        .then_some(binding)
}

/// Read the binding at `path` under the private-path rule, or `None` when it
/// is missing, unsafe or malformed.
pub fn read_binding(path: &Path) -> Option<Binding> {
    if !super::state::exists(path) {
        return None;
    }
    parse_binding(&super::state::read(path, 4096).ok()?)
}

/// The generation an attach reply admitted for this shim's route, or `None`
/// when the reply admitted none (a refusal, no `host`, an older daemon).
pub fn admitted_generation(reply: &Value) -> Option<i64> {
    let host = reply.get("host")?;
    (host.get("kind").and_then(Value::as_str) == Some("t3") && host.get("refused").is_none())
        .then(|| host.get("generation").and_then(Value::as_i64))
        .flatten()
        .filter(|generation| *generation >= 1)
}

/// The route generation an attach or heartbeat reply offers (§4.1 step 1:
/// `ring_offer: {generation}`), or `None`.
pub fn offered_generation(reply: &Value) -> Option<i64> {
    reply
        .get("ring_offer")?
        .get("generation")?
        .as_i64()
        .filter(|generation| *generation >= 1)
}

/// Whether a reply confirms the T3 ring path (§4.1 step 2: `ring_via: "t3"`).
pub fn rings_via_t3(reply: &Value) -> bool {
    reply.get("ring_via").and_then(Value::as_str) == Some("t3")
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
