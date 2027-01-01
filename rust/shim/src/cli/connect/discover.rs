//! `connect_cli.discover`: one row per place a selected client keeps the
//! daemon URL (the Codex rows come from `codex.rs`, read asynchronously),
//! plus the environment rows, which are only named: the shell's own URL and the
//! Windows one. The unattended-update schedule rows are `schedule.rs`'s.
//! Which login a row names is decided in `login.rs`.
use super::files::{self, Read};
use super::login::{Held, Logins, Use};
use super::pair::{Layer, Over, shown};
use super::pyjson::{self, Dict, J};
use super::starts::Starts;
use super::{Cred, Refusal, paths, url};
use super::{
    DEFAULT_URL, DESKTOP_SERVER, FILE_KEY, NO_SPAWN_KEY, SERVER, STATE_KEY, TOKEN_KEY, URL_KEY,
};
use crate::cli::entries::folders::app_name;
use crate::cli::entries::json::{self, Part, Place};
use crate::cli::entries::{self, Entry};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a look found at each place it read: its name for a message, and its
/// content, which can hold a token and is only ever compared.
pub(super) type Seen = Vec<(String, String)>;

/// The places that are not the same in two looks.
pub(super) fn differing(before: &Seen, now: &Seen) -> Vec<String> {
    let gone = before.iter().filter(|place| !now.contains(place));
    let new = now.iter().filter(|place| !before.contains(place));
    let mut names: Vec<String> = Vec::new();
    for (name, _) in gone.chain(new) {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

pub(super) struct Ctx {
    pub url: String,
    pub remote: bool,
    pub logins: Logins,
    pub clients: Vec<&'static str>,
    /// `--client` names Google Antigravity itself, rather than `all`.
    pub antigravity_named: bool,
    pub layout: Option<paths::Layout>,
    /// What the last look at every place found.
    pub seen: RefCell<Seen>,
    /// Who else reads Claude Code's settings, as the last look found it.
    pub around: RefCell<Around>,
    /// What has Codex pass on a token file or a token that it inherits, where
    /// its entry names none itself: that entry, or a project.
    pub codex_takes_a_login: RefCell<Option<String>>,
    /// The folders that sessions start in.
    pub starts: Starts,
}

/// Claude Code's settings and what lies over them.
#[derive(Default)]
pub(super) struct Around {
    pub over: Over,
    pub settings: Layer,
    /// Why `connect` cannot change them.
    pub fixed: Option<String>,
}

/// A value with its names in order, so that another order is no change.
fn ordered(value: &J) -> J {
    match value {
        J::Dict(dict) => {
            let mut dict: Dict = dict
                .iter()
                .map(|(key, value)| (key.clone(), ordered(value)))
                .collect();
            dict.sort_by(|a, b| a.0.cmp(&b.0));
            J::Dict(dict)
        }
        J::List(items) => J::List(items.iter().map(ordered).collect()),
        other => other.clone(),
    }
}

impl Ctx {
    /// Note what `place` holds. Every place a look reads is noted, also one
    /// that has nothing to change.
    pub(super) fn note(&self, place: String, content: String) {
        self.seen.borrow_mut().push((place, content));
    }

    /// The entry at `place` in its file, noted.
    fn entry<'a>(&self, place: &Place, data: &'a Dict) -> Option<&'a J> {
        let found = place.within(data);
        self.note(
            format!("{}: {}", app_name(place.app), place.path.display()),
            found.map_or_else(String::new, |entry| pyjson::dumps(&ordered(entry), false)),
        );
        found
    }

    fn shim(&self) -> Result<String, Refusal> {
        match &self.layout {
            Some(layout) if files::is_file(&layout.launcher)? => paths::show(&layout.launcher),
            _ => Ok("<shim path>".to_owned()),
        }
    }
}

pub(super) type Edits = Vec<(String, Option<String>)>;
/// `{key: [old, new]}` as displayed, in key order.
pub(super) type Changes = Vec<(String, Option<String>, Option<String>)>;

/// Why an entry that somebody else changed in the meantime stays.
pub(super) const CHANGED: &str = "it changed while connect ran, so it was left as it is now";

pub(super) struct JsonSpec {
    pub place: Place,
    /// The entry the edits were planned from; `None` for settings that have
    /// no block of variables yet.
    pub seen: Option<Entry>,
    pub edits: Edits,
}

pub(super) struct Row {
    pub client: &'static str,
    pub place: &'static str,
    pub file: Option<String>,
    pub key: Option<String>,
    pub state: &'static str,
    pub changes: Changes,
    pub detail: String,
    pub notes: Vec<String>,
    pub backup: Option<String>,
    pub created: bool,
    pub json: Option<JsonSpec>,
    /// `"_credential" in row`, and its value.
    pub credential: Option<Option<Cred>>,
    /// What the entry holds now, for a row `connect` can write.
    pub held: Option<Held>,
    /// A Codex row: the Codex home its app-server writes.
    pub codex: Option<PathBuf>,
    /// Claude Code's settings or Codex's entry stay for something that lies over
    /// them.
    pub held_up: bool,
    /// The Codex registration row: the environment shown and confirmed.
    pub codex_after: Option<serde_json::Map<String, serde_json::Value>>,
    /// The unattended-update schedule row: what it re-creates.
    pub schedule: Option<super::schedule::Plan>,
}

pub(super) fn row(
    client: &'static str,
    place: &'static str,
    file: Option<&Path>,
    key: Option<&str>,
    state: &'static str,
) -> Result<Row, Refusal> {
    Ok(Row {
        client,
        place,
        file: file.map(paths::show).transpose()?,
        key: key.map(str::to_owned),
        state,
        changes: Vec::new(),
        detail: String::new(),
        notes: Vec::new(),
        backup: None,
        created: false,
        json: None,
        credential: None,
        held: None,
        codex: None,
        held_up: false,
        codex_after: None,
        schedule: None,
    })
}

pub(super) fn manual(
    client: &'static str,
    place: &'static str,
    file: Option<&Path>,
    key: Option<&str>,
    detail: String,
) -> Result<Row, Refusal> {
    let mut found = row(client, place, file, key, "manual")?;
    found.detail = detail;
    Ok(found)
}

impl Row {
    /// The entry stays as it is, and why.
    pub(super) fn stay(&mut self, why: String) {
        self.state = "manual";
        self.changes.clear();
        self.notes.clear();
        self.detail = why;
    }

    /// Bring the row up to the login that was decided and stored after the
    /// plan was made.
    pub(super) fn settle(&mut self, logins: &Logins) {
        if self.state != "change" {
            return;
        }
        let Some(held) = &self.held else { return };
        match logins.of(self.client, held) {
            Use::Stay => {
                let why = logins.reason(self.client, held);
                self.stay(why);
            }
            Use::File(file) => self.name_file(&file),
            Use::Keep | Use::Nothing => {}
        }
    }

    /// Once the logins are stored, directly before the writes: the entry gets a
    /// login file only when that is there for it, else it stays as it is.
    pub(super) fn keep_to_stored(&mut self, logins: &Logins) {
        let Some(held) = self.held.as_ref().filter(|_| self.state == "change") else {
            return;
        };
        // Codex's own copy of a token is written together with its entry.
        let copy = self
            .codex
            .as_deref()
            .map(crate::setup::codex::token_copy_path);
        let missing = self.changes.iter().any(|(key, _, new)| {
            (key == FILE_KEY || key == "token_file")
                && new.as_deref().is_some_and(|file| {
                    !file.is_empty()
                        && copy.as_deref() != Some(Path::new(file))
                        && !logins.may_name(self.client, file)
                })
        });
        if missing {
            let why = logins.reason(self.client, held);
            self.stay(why);
        }
    }

    fn name_file(&mut self, file: &str) {
        for (key, _, new) in &mut self.changes {
            if (key == FILE_KEY || key == "token_file") && new.is_some() {
                *new = Some(file.to_owned());
            }
        }
        if let Some(spec) = &mut self.json {
            for (key, value) in &mut spec.edits {
                if key == FILE_KEY && value.is_some() {
                    *value = Some(file.to_owned());
                }
            }
        }
        if let Some(after) = &mut self.codex_after
            && after.contains_key(FILE_KEY)
        {
            after.insert(FILE_KEY.to_owned(), file.into());
        }
        if let Some(plan) = &mut self.schedule
            && plan.token_file.is_some()
        {
            plan.token_file = Some(file.to_owned());
        }
        if matches!(self.credential, Some(Some(Cred::File(_)))) {
            self.credential = Some(Some(Cred::File(file.to_owned())));
        }
    }

    pub(super) fn public(&self) -> J {
        let text = |value: &Option<String>| value.clone().map_or(J::Null, J::Str);
        J::Dict(vec![
            ("client".into(), J::Str(self.client.into())),
            ("place".into(), J::Str(self.place.into())),
            ("file".into(), text(&self.file)),
            ("key".into(), text(&self.key)),
            ("state".into(), J::Str(self.state.into())),
            (
                "changes".into(),
                J::Dict(
                    self.changes
                        .iter()
                        .map(|(key, old, new)| (key.clone(), J::List(vec![text(old), text(new)])))
                        .collect(),
                ),
            ),
            ("detail".into(), J::Str(self.detail.clone())),
            (
                "notes".into(),
                J::List(self.notes.iter().cloned().map(J::Str).collect()),
            ),
            ("backup".into(), text(&self.backup)),
            ("created".into(), J::Bool(self.created)),
        ])
    }
}

/// `d.get(key, default)` keeping an explicit null apart from an absent key.
fn raw<'a>(dict: &'a Dict, key: &str) -> Option<&'a J> {
    dict.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn get_str<'a>(dict: &'a Dict, key: &str) -> Option<&'a str> {
    pyjson::get(dict, key).and_then(J::as_str)
}

fn truthy(dict: &Dict, key: &str) -> bool {
    pyjson::get(dict, key).is_some_and(J::truthy)
}

pub(super) fn after(env: &Dict, edits: &Edits) -> Dict {
    let mut result = env.clone();
    for (key, value) in edits {
        match value {
            None => pyjson::remove(&mut result, key),
            Some(value) => pyjson::set(&mut result, key, J::Str(value.clone())),
        }
    }
    result
}

pub(super) fn changes(env: &Dict, edits: &Edits) -> Result<Changes, Refusal> {
    let mut sorted: Vec<_> = edits.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut shown = Vec::new();
    for (key, new) in sorted {
        let old = pyjson::get(env, key);
        let pair = if key == TOKEN_KEY {
            (
                old.is_some_and(J::truthy)
                    .then(|| "<literal token>".to_owned()),
                new.as_ref().map(|_| "<literal token>".to_owned()),
            )
        } else if key == URL_KEY {
            let old = match old {
                None => None,
                Some(value) => Some(url::shown(&value.py_str()?)?),
            };
            (old, new.clone())
        } else {
            (old.map(J::py_str).transpose()?, new.clone())
        };
        shown.push((key.clone(), pair.0, pair.1));
    }
    Ok(shown)
}

/// `_credential(env)`: the file wins.
pub(super) fn credential(env: &Dict) -> Result<Option<Cred>, Refusal> {
    if let Some(value) = pyjson::get(env, FILE_KEY).filter(|v| v.truthy()) {
        return Ok(Some(Cred::File(value.py_str()?)));
    }
    if let Some(value) = pyjson::get(env, TOKEN_KEY).filter(|v| v.truthy()) {
        return Ok(Some(Cred::Literal(value.py_str()?)));
    }
    Ok(None)
}

/// Whether the entry names this token file, or the same login for the target
/// in that bank's own folder, where `update` and the installers put it.
fn names_login(env: &Dict, ctx: &Ctx, client: &str, token_file: &str) -> bool {
    get_str(env, FILE_KEY).is_some_and(|held| {
        held == token_file
            || (get_str(env, URL_KEY) == Some(ctx.url.as_str())
                && ctx.logins.same(client, held, token_file))
    })
}

/// What the variables `env` of an entry hold.
fn held(env: &Dict) -> Held {
    Held::new(
        get_str(env, URL_KEY),
        get_str(env, FILE_KEY),
        get_str(env, TOKEN_KEY),
    )
}

/// Why an entry of `client` is the user's own to change: its row says what to do.
pub(super) fn customised(env: &Dict, ctx: &Ctx, client: &str) -> Option<String> {
    let text = |key| {
        pyjson::get(env, key).is_none_or(|value| matches!(value, J::Str(_)) || !value.truthy())
    };
    if entries::other_spelling(env.iter().map(|(name, _)| name.as_str()), cfg!(windows)) {
        Some(another_spelling())
    } else if held(env).has_variable() {
        Some(from_a_variable(ctx))
    } else if !text(URL_KEY) || !text(FILE_KEY) {
        Some(
            "the address or the token file in its entry is not text, so connect leaves it alone; fix it by hand, then re-run"
                .to_owned(),
        )
    } else {
        half_a_path(&held(env), ctx, client)
    }
}

/// Only the app knows which folder half a path starts in, so whose login that is
/// cannot be told. One that this run was given takes its place.
pub(super) fn half_a_path(held: &Held, ctx: &Ctx, client: &str) -> Option<String> {
    let file = held.half_path()?;
    ctx.logins.given_for(client).is_none().then(|| {
        format!(
            "its token file {file} is not named by a full path, so connect leaves it alone. Name the token file by its full path, then run connect again"
        )
    })
}

pub(super) fn another_spelling() -> String {
    format!(
        "it names a variable of Pseudolife's in another spelling, which Windows takes for the same one. Write {URL_KEY}, {FILE_KEY} and {TOKEN_KEY} in capitals there, then run connect again"
    )
}

pub(super) fn from_a_variable(ctx: &Ctx) -> String {
    format!(
        "its entry takes its address or its token file from a variable, so connect leaves it alone. Set the address to {} together with a token file for it",
        ctx.url
    )
}

/// `None`: the entry stays as it is.
fn registration_edits(env: &Dict, ctx: &Ctx, client: &str) -> Result<Option<Edits>, Refusal> {
    let mut edits = Vec::new();
    if get_str(env, URL_KEY) != Some(ctx.url.as_str()) {
        edits.push((URL_KEY.to_owned(), Some(ctx.url.clone())));
    }
    match ctx.logins.of(client, &held(env)) {
        Use::Stay => return Ok(None),
        Use::Keep => {}
        Use::File(file) => {
            if !names_login(env, ctx, client, &file) {
                edits.push((FILE_KEY.to_owned(), Some(file)));
            }
            if pyjson::has(env, TOKEN_KEY) {
                edits.push((TOKEN_KEY.to_owned(), None));
            }
        }
        Use::Nothing => edits.extend(
            [FILE_KEY, TOKEN_KEY]
                .into_iter()
                .filter(|key| pyjson::has(env, key))
                .map(|key| (key.to_owned(), None)),
        ),
    }
    if ctx.remote {
        let current = match raw(env, NO_SPAWN_KEY) {
            None => String::new(),
            Some(value) => value.py_str()?,
        };
        let current = pyjson::py_strip(&current).to_ascii_lowercase();
        if !matches!(current.as_str(), "1" | "true" | "yes" | "on") {
            edits.push((NO_SPAWN_KEY.to_owned(), Some("1".to_owned())));
        }
    }
    Ok(Some(edits))
}

/// `None`: the settings stay as they are. `fallback` is the token file the
/// registration names, for settings without a login.
fn settings_edits(env: &Dict, ctx: &Ctx, fallback: Option<&str>) -> Option<Edits> {
    let mut edits = Vec::new();
    let has_credential = truthy(env, FILE_KEY) || truthy(env, TOKEN_KEY);
    let (wanted, drop_token) = match ctx.logins.of("claude-code", &held(env)) {
        Use::Stay => return None,
        Use::File(file) => (Some(file), true),
        // A bank that asks for no login gets none from here either.
        Use::Keep if has_credential || !ctx.logins.needs_login() => (None, false),
        Use::Keep => (fallback.map(str::to_owned), false),
        Use::Nothing => {
            if pyjson::has(env, FILE_KEY) {
                edits.push((FILE_KEY.to_owned(), None));
            }
            (None, true)
        }
    };
    if let Some(wanted) = wanted.filter(|w| !w.is_empty())
        && !names_login(env, ctx, "claude-code", &wanted)
    {
        edits.push((FILE_KEY.to_owned(), Some(wanted)));
    }
    if drop_token && pyjson::has(env, TOKEN_KEY) {
        edits.push((TOKEN_KEY.to_owned(), None));
    }
    let file_edited = edits.iter().any(|(key, _)| key == FILE_KEY);
    if get_str(env, URL_KEY) != Some(ctx.url.as_str())
        && (pyjson::has(env, URL_KEY) || ctx.url != DEFAULT_URL || file_edited)
    {
        edits.push((URL_KEY.to_owned(), Some(ctx.url.clone())));
    }
    Some(edits)
}

pub(super) fn notes(env: &Dict, ctx: &Ctx, edits: &Edits, command: Option<&str>) -> Vec<String> {
    let mut found = Vec::new();
    if truthy(&after(env, edits), TOKEN_KEY) {
        found.push(format!(
            "keeps its literal {TOKEN_KEY}: pass --token-file to replace it with an owner-only token file"
        ));
    }
    if truthy(env, STATE_KEY) {
        found.push(format!(
            "sets a fixed {STATE_KEY}, which is not keyed by the daemon URL: the coordination adapter refuses a state bound to another bank; remove it and use PSEUDOLIFE_AGENT_STATE_DIR"
        ));
    }
    if let (Some(command), Some(layout)) = (command, &ctx.layout)
        && !paths::same_path(Path::new(command), &layout.launcher)
    {
        found.push(format!(
            "runs {command}, not the shim launcher; connect leaves the command alone (`pseudolife-mcp update --clients-only` moves it)"
        ));
    }
    found
}

fn register_command(client: &str, ctx: &Ctx) -> Result<String, Refusal> {
    let token = ctx.logins.file_to_name().unwrap_or("<token file>");
    let shim = ctx.shim()?;
    let mut pairs = Vec::new();
    if ctx.remote {
        pairs.push(format!("{NO_SPAWN_KEY}=1"));
    }
    pairs.push(format!("{FILE_KEY}={token}"));
    pairs.push(format!("{URL_KEY}={}", ctx.url));
    let flags = |flag: &str, writer: &str| {
        std::iter::once(format!("PSEUDOLIFE_WRITER_ID={writer}"))
            .chain(pairs.iter().cloned())
            .map(|pair| format!("{flag} {pair}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    Ok(match client {
        "claude-code" => format!(
            "claude mcp add --scope user {SERVER} {} \"--\" {shim}",
            flags("-e", "claude-code")
        ),
        "codex" => format!(
            "codex mcp add {SERVER} {} \"--\" {shim}",
            flags("--env", "codex")
        ),
        "gemini" => format!(
            "gemini mcp add -s user {} {SERVER} {shim}",
            flags("-e", "gemini")
        ),
        "antigravity" => {
            let (sh, ps) = install_arguments(ctx.remote, &ctx.url, ctx.logins.file_to_name());
            format!(
                "rerun the installer for Google Antigravity: ops/install.sh --client antigravity{sh} (Windows: ops\\install.ps1 -Client antigravity{ps})"
            )
        }
        _ => desktop_install_command(ctx.remote, &ctx.url, ctx.logins.file_to_name()),
    })
}

/// A word a POSIX shell reads back unchanged (single quotes when needed).
pub(super) fn sh_word(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// A word PowerShell reads back unchanged (single quotes when needed).
pub(super) fn ps_word(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./\\-".contains(&b))
    {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "''"))
}

/// The installer run that registers Claude Desktop with the native client.
fn desktop_install_command(remote: bool, url: &str, token: Option<&str>) -> String {
    let (sh, ps) = install_arguments(remote, url, token);
    format!(
        "rerun the native installer for Claude Desktop: PSEUDOLIFE_SHIM_ENGINE=native ops/install.sh --client claude-desktop{sh} (Windows: $env:PSEUDOLIFE_SHIM_ENGINE='native'; ops\\install.ps1 -Client claude-desktop{ps})"
    )
}

/// The connection arguments of an installer run, for each shell. The daemon
/// URL and token file are kept whenever they differ from the installer's
/// defaults (a remote daemon, a non-default local port, an SSH tunnel to a
/// loopback port), and a loopback URL that carries a token file is a
/// client-only install, so the installer wires the client to that daemon
/// instead of setting one up here. Values are quoted for each shell.
fn install_arguments(remote: bool, url: &str, token: Option<&str>) -> (String, String) {
    let keep_url = remote || url != DEFAULT_URL || token.is_some();
    let token = token
        .map(|t| (sh_word(t), ps_word(t)))
        .or_else(|| remote.then(|| ("<token file>".to_owned(), "<token file>".to_owned())));
    let client_only = !remote && token.is_some();
    let (mut sh, mut ps) = (String::new(), String::new());
    if keep_url {
        sh += &format!(" --daemon-url {}", sh_word(url));
        ps += &format!(" -DaemonUrl {}", ps_word(url));
    }
    if let Some((sh_token, ps_token)) = &token {
        sh += &format!(" --token-file {sh_token}");
        ps += &format!(" -TokenFile {ps_token}");
    }
    if client_only {
        sh += " --client-only";
        ps += " -ClientOnly";
    }
    (sh, ps)
}

pub(super) fn absent(client: &'static str, ctx: &Ctx) -> Result<Row, Refusal> {
    let mut found = row(client, "registration", None, None, "absent")?;
    found.detail = format!(
        "no registration; connect never creates one. To register: {}",
        register_command(client, ctx)?
    );
    Ok(found)
}

/// The row for an entry that starts the shim, or the manual row for any
/// other one.
fn registration(ctx: &Ctx, client: &'static str, place: &Place, entry: &J) -> Result<Row, Refusal> {
    match entry {
        J::Dict(dict) if json::is_program(entry) => {
            json_registration(ctx, client, place, entry, dict)
        }
        _ => non_shim(client, &place.path, place.key(), entry),
    }
}

fn json_registration(
    ctx: &Ctx,
    client: &'static str,
    place: &Place,
    whole: &J,
    entry: &Dict,
) -> Result<Row, Refusal> {
    let (path, key) = (place.path.as_path(), place.key());
    let empty = Vec::new();
    let env = match raw(entry, "env") {
        None | Some(J::Null) => &empty,
        Some(J::Dict(env)) => env,
        Some(_) => {
            return manual(
                client,
                "registration",
                Some(path),
                Some(key),
                format!("mcpServers.{key}.env is not a JSON object; fix it by hand, then re-run"),
            );
        }
    };
    if let Some(detail) = customised(env, ctx, client) {
        return manual(client, "registration", Some(path), Some(key), detail);
    }
    let Some(edits) = registration_edits(env, ctx, client)? else {
        let why = ctx.logins.reason(client, &held(env));
        return manual(client, "registration", Some(path), Some(key), why);
    };
    let command = get_str(entry, "command").ok_or_else(|| Refusal(format!("{}: mcpServers.{key}.command is not a string; re-register this client with its stdio shim command", path.display())))?;
    let state = if edits.is_empty() {
        "current"
    } else {
        "change"
    };
    let mut found = row(client, "registration", Some(path), Some(key), state)?;
    found.changes = changes(env, &edits)?;
    found.notes = notes(env, ctx, &edits, Some(command));
    found.credential = Some(credential(&after(env, &edits))?);
    found.held = Some(held(env));
    found.json = Some(JsonSpec {
        place: place.clone(),
        seen: Some(place.entry(whole)),
        edits,
    });
    Ok(found)
}

fn non_shim(client: &'static str, path: &Path, key: &str, entry: &J) -> Result<Row, Refusal> {
    let kind = entry
        .as_dict()
        .and_then(|entry| pyjson::get(entry, "type"))
        .filter(|kind| kind.truthy())
        .map(J::py_str)
        .transpose()?
        .unwrap_or_else(|| "unknown".to_owned());
    manual(
        client,
        "registration",
        Some(path),
        Some(key),
        format!(
            "not a stdio registration of the shim (type: {kind}); connect rewrites only the shim's own. Re-register it: {SERVER} over stdio"
        ),
    )
}

fn data_of(read: Read) -> (Option<Dict>, Option<String>) {
    match read {
        Read::Missing => (None, None),
        Read::Error(error) => (None, Some(error)),
        Read::Ok(data) => (Some(data), None),
    }
}

fn claude_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    let place = json::claude_registration()?;
    let path = &place.path;
    let (data, error) = data_of(files::read_json(path)?);
    if let Some(error) = error {
        return Ok(vec![manual(
            "claude-code",
            "registration",
            Some(path),
            Some(place.key()),
            error,
        )?]);
    }
    let data = data.unwrap_or_default();
    look_around(ctx, &data)?;
    let mut rows = Vec::new();
    if let Some(entry) = ctx.entry(&place, &data) {
        rows.push(registration(ctx, "claude-code", &place, entry)?);
    }
    for scoped in json::claude_projects(path, &data) {
        let Part::Project(project) = &scoped.part else {
            continue;
        };
        rows.push(manual(
            "claude-code",
            "project",
            Some(path),
            Some(&format!("projects[\"{project}\"].mcpServers.{SERVER}")),
            "a project-scoped registration: connect does not rewrite project scopes. Edit its env by hand, or remove it so the user-scope registration applies".to_owned(),
        )?);
    }
    let cwd = std::env::current_dir().map_err(|_| Refusal("the current directory cannot be read; change to an accessible directory and re-run connect".into()))?;
    let cwd = paths::base(cwd.to_str().ok_or_else(|| Refusal("the current directory is not Unicode; change to a Unicode directory and re-run connect".into()))?)?;
    let local = cwd.join(".mcp.json");
    let (local_data, local_error) = data_of(files::read_json(&local)?);
    let scoped = local_data
        .as_ref()
        .and_then(|data| pyjson::get(data, "mcpServers")?.as_dict())
        .is_some_and(|scoped| pyjson::has(scoped, SERVER));
    if local_error.is_some() || scoped {
        rows.push(manual(
            "claude-code",
            "project",
            Some(&local),
            Some(&format!("mcpServers.{SERVER}")),
            local_error.unwrap_or_else(|| {
                "a project-scoped registration in this directory's .mcp.json: connect does not rewrite project scopes; edit it by hand".to_owned()
            }),
        )?);
    }
    match rows.iter().position(|row| row.place == "registration") {
        None => rows.insert(0, absent("claude-code", ctx)?),
        Some(index) => {
            // Noted as well where the registration stays.
            let settings = settings_row(ctx, &rows[index]);
            if matches!(rows[index].state, "current" | "change") {
                rows.insert(index + 1, settings?);
            }
        }
    }
    Ok(rows)
}

/// Note what lies over Claude Code's settings, where `data` is its own file.
fn look_around(ctx: &Ctx, data: &Dict) -> Result<(), Refusal> {
    let place = json::claude_settings()?;
    let mut around = Around {
        over: Over::look(data, &place.path, &ctx.starts, false),
        ..Around::default()
    };
    match data_of(files::read_json(&place.path)?) {
        (_, Some(why)) => around.fixed = Some(why),
        (Some(settings), _) => {
            if let Some(env) = place.within(&settings).and_then(J::as_dict) {
                around.settings = Layer::over(env, cfg!(windows));
                around.fixed = customised(env, ctx, "claude-code");
            }
        }
        _ => {}
    }
    for (who, text) in around.over.seen() {
        ctx.note(who, text);
    }
    *ctx.around.borrow_mut() = around;
    Ok(())
}

/// Why the settings `env` cannot take `edits`.
fn settings_held_up(ctx: &Ctx, env: &Dict, edits: &Edits) -> Option<String> {
    let after = Layer::of(&after(env, edits));
    ctx.around.borrow().over.holds(&Layer::of(env), &after)
}

/// Look once more at what a write of `row` rests on: Claude Code's settings
/// and its entries lie over each other, and an entry without a login takes the
/// one that Windows gives. `Err` says why it is not written.
pub(super) fn still_goes(ctx: &Ctx, row: &Row) -> Result<(), String> {
    let Some(spec) = &row.json else {
        return Ok(());
    };
    let names_a_login = spec
        .edits
        .iter()
        .any(|(key, value)| key == FILE_KEY && value.is_some())
        || spec.seen.as_ref().is_some_and(|seen| {
            seen.file.text().is_some_and(|file| !file.is_empty())
                && !spec.edits.iter().any(|(key, _)| key == FILE_KEY)
        });
    if !names_a_login
        && !ctx.logins.needs_login()
        && FROM_WINDOWS.contains(&row.client)
        && !row
            .held
            .as_ref()
            .is_some_and(|held| ctx.logins.is_there(held))
        && let Some(why) = windows_login(ctx)
    {
        return Err(why);
    }
    // Nothing lies over Claude Code's entry, and nothing under one with a login.
    if row.client != "claude-code" || (names_a_login && row.place != "settings") {
        return Ok(());
    }
    ctx.starts.forget();
    let read = |place: &Place| match files::read_json(&place.path) {
        Ok(Read::Ok(data)) => Ok(data),
        Ok(Read::Missing) => Ok(Vec::new()),
        Ok(Read::Error(why)) => Err(why),
        Err(why) => Err(why.0),
    };
    let own = json::claude_registration().map_err(|why| why.0)?;
    let settings = json::claude_settings().map_err(|why| why.0)?;
    let (data, now) = (read(&own)?, read(&settings)?);
    let variables =
        |found: Option<&J>| -> Dict { found.and_then(J::as_dict).cloned().unwrap_or_default() };
    let env = variables(settings.within(&now));
    let over = Over::look(&data, &settings.path, &ctx.starts, false);
    if row.place == "settings" {
        let entry = own.within(&data).and_then(J::as_dict);
        let entry = variables(entry.and_then(|entry| pyjson::get(entry, "env")));
        let after = Layer::of(&after(&env, &spec.edits));
        return match over.with(&entry).holds(&Layer::of(&env), &after) {
            Some(why) => Err(why),
            None => Ok(()),
        };
    }
    match claude_would_send(ctx, &over, &Layer::over(&env, cfg!(windows))) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// Claude Code's entry can take a half of its connection from the settings.
/// Before those name no login any more, it gets what it uses now into itself,
/// and changes after them. `false` when there is no such login: then the entry
/// changes first.
pub(super) fn close_entry(rows: &mut [Row]) -> Result<bool, String> {
    let of = |rows: &[Row], place: &str| {
        rows.iter().position(|row| {
            row.client == "claude-code" && row.place == place && row.state == "change"
        })
    };
    let Some(settings) = of(rows, "settings") else {
        return Ok(false);
    };
    let below = rows[settings].held.clone().unwrap_or_default();
    if !below.has_login() {
        return Ok(false);
    }
    let Some(entry) = of(rows, "registration") else {
        return Ok(true);
    };
    let own = rows[entry].held.clone().unwrap_or_default();
    let mut edits: Edits = Vec::new();
    if let Some(url) = below.url.filter(|_| own.url.is_none()) {
        edits.push((URL_KEY.to_owned(), Some(url)));
    }
    // A token file there counts before a token of its own.
    match (own.file, below.file, below.token) {
        (Some(_), ..) => {}
        (None, Some(file), _) => edits.push((FILE_KEY.to_owned(), Some(file))),
        (None, None, token) if own.token.is_none() => edits.push((TOKEN_KEY.to_owned(), token)),
        _ => {}
    }
    if edits.is_empty() {
        return Ok(true);
    }
    // What goes into the entry is what the settings say now.
    let from = rows[settings].json.as_ref().ok_or(CHANGED)?;
    let crate::cli::entries::Found::Entry(now) = from.place.read() else {
        return Err(CHANGED.to_owned());
    };
    if from.seen.as_ref() != Some(&now) {
        return Err(CHANGED.to_owned());
    }
    let spec = rows[entry].json.as_mut().ok_or(CHANGED)?;
    let seen = spec.seen.as_ref().ok_or(CHANGED)?;
    match spec.place.edit(seen, &edits)? {
        crate::cli::entries::Replaced::Changed => return Err(CHANGED.to_owned()),
        crate::cli::entries::Replaced::Done { backup } => {
            rows[entry].backup = backup.map(|path| path.to_string_lossy().into_owned());
        }
    }
    let spec = rows[entry].json.as_mut().ok_or(CHANGED)?;
    let crate::cli::entries::Found::Entry(now) = spec.place.read() else {
        return Err(CHANGED.to_owned());
    };
    spec.seen = Some(now);
    for (key, _) in edits {
        if key != URL_KEY && !spec.edits.iter().any(|(edited, _)| *edited == key) {
            spec.edits.push((key, None));
        }
    }
    Ok(true)
}

/// Where Claude Code's entry would get a login from that it does not name.
/// One that the settings have for this very bank may.
fn claude_would_send(ctx: &Ctx, over: &Over, settings: &Layer) -> Option<String> {
    let [url, file, token] = settings.values();
    let for_it = Held::new(url, file, token).belongs();
    let own = for_it.is_some() && for_it == crate::bank_address::Address::parse(&ctx.url).ok();
    let from = if settings.has_login() && !own {
        "Claude Code's settings name".to_owned()
    } else {
        format!("{} names", shown(over.login()?))
    };
    Some(format!(
        "{} asks for no login, and {from} one that would go along. Take it out there, then run connect again",
        ctx.url
    ))
}

fn settings_row(ctx: &Ctx, registration: &Row) -> Result<Row, Refusal> {
    let place = json::claude_settings()?;
    let path = place.path.clone();
    let (data, error) = data_of(files::read_json(&path)?);
    if let Some(error) = error {
        return manual("claude-code", "settings", Some(&path), Some("env"), error);
    }
    let empty = Vec::new();
    let block = ctx.entry(&place, data.as_ref().unwrap_or(&empty));
    let env = match block {
        None => &empty,
        Some(J::Dict(env)) => env,
        Some(_) => {
            return manual(
                "claude-code",
                "settings",
                Some(&path),
                Some("env"),
                "settings.json 'env' is not an object; fix it by hand, then re-run".to_owned(),
            );
        }
    };
    let fallback = match &registration.credential {
        Some(Some(Cred::File(file))) => Some(file.as_str()),
        _ => None,
    };
    if let Some(detail) = customised(env, ctx, "claude-code") {
        return manual("claude-code", "settings", Some(&path), Some("env"), detail);
    }
    let Some(edits) = settings_edits(env, ctx, fallback) else {
        let why = ctx.logins.reason("claude-code", &held(env));
        return manual("claude-code", "settings", Some(&path), Some("env"), why);
    };
    let why = (!edits.is_empty())
        .then(|| settings_held_up(ctx, env, &edits))
        .flatten();
    if let Some(why) = why {
        let mut stays = manual(
            "claude-code",
            "settings",
            Some(&path),
            Some("env"),
            format!("they stay as they are, for Claude Code's hooks: {why}"),
        )?;
        stays.held_up = true;
        return Ok(stays);
    }
    let state = if edits.is_empty() {
        "current"
    } else {
        "change"
    };
    let mut found = row("claude-code", "settings", Some(&path), Some("env"), state)?;
    found.changes = changes(env, &edits)?;
    if truthy(&after(env, &edits), TOKEN_KEY) {
        found.notes = vec![format!(
            "keeps its literal {TOKEN_KEY}: pass --token-file to replace it"
        )];
    }
    found.credential = Some(credential(&after(env, &edits))?);
    found.held = Some(held(env));
    found.json = Some(JsonSpec {
        seen: block.map(|block| place.entry(block)),
        place,
        edits,
    });
    Ok(found)
}

/// The manual row for a Desktop entry this client's registrar wrote under the
/// old server name.
/// `install` is the installer run for this bank ([`desktop_install_command`]).
fn legacy_desktop_note(install: &str) -> String {
    format!(
        "the entry's old name {SERVER}: the Desktop registrar moves it to {DESKTOP_SERVER}; {install}; re-run connect after that"
    )
}

fn desktop_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    let mut rows = Vec::new();
    for [place, earlier] in json::claude_desktop()? {
        let path = &place.path;
        let (data, error) = data_of(files::read_json(path)?);
        if let Some(error) = error {
            rows.push(manual(
                "claude-desktop",
                "registration",
                Some(path),
                Some(place.key()),
                error,
            )?);
            continue;
        }
        let data = data.unwrap_or_default();
        if let Some(entry) = ctx.entry(&place, &data) {
            rows.push(registration(ctx, "claude-desktop", &place, entry)?);
        }
        if let Some(legacy) = ctx.entry(&earlier, &data) {
            let own = legacy
                .as_dict()
                .and_then(|legacy| pyjson::get(legacy, "env"))
                .and_then(J::as_dict)
                .is_some_and(|env| get_str(env, "PSEUDOLIFE_WRITER_ID") == Some("claude-desktop"));
            rows.push(manual(
                "claude-desktop",
                "registration",
                Some(path),
                Some(earlier.key()),
                if own {
                    legacy_desktop_note(&desktop_install_command(
                        ctx.remote,
                        &ctx.url,
                        ctx.logins.file_to_name(),
                    ))
                } else {
                    format!(
                        "a {SERVER} entry the Desktop registrar did not write (its env does not set PSEUDOLIFE_WRITER_ID=claude-desktop); left as it is"
                    )
                },
            )?);
        }
    }
    if rows.is_empty() {
        rows.push(absent("claude-desktop", ctx)?);
    }
    Ok(rows)
}

fn gemini_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    let place = json::gemini()?.swap_remove(0);
    let (data, error) = data_of(files::read_json(&place.path)?);
    if let Some(error) = error {
        return Ok(vec![manual(
            "gemini",
            "registration",
            Some(&place.path),
            Some(place.key()),
            error,
        )?]);
    }
    let data = data.unwrap_or_default();
    Ok(vec![match ctx.entry(&place, &data) {
        Some(entry) => registration(ctx, "gemini", &place, entry)?,
        None => absent("gemini", ctx)?,
    }])
}

/// Google Antigravity's row, or none on a computer without it: such a user
/// is told about it only when `--client` names it.
fn antigravity_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    let place = json::antigravity()?;
    if !place.path.parent().is_some_and(Path::is_dir) {
        return if ctx.antigravity_named {
            Ok(vec![absent("antigravity", ctx)?])
        } else {
            Ok(Vec::new())
        };
    }
    let (data, error) = data_of(files::read_json(&place.path)?);
    if let Some(error) = error {
        return Ok(vec![manual(
            "antigravity",
            "registration",
            Some(&place.path),
            Some(place.key()),
            error,
        )?]);
    }
    let data = data.unwrap_or_default();
    match ctx.entry(&place, &data) {
        Some(entry) => Ok(vec![registration(ctx, "antigravity", &place, entry)?]),
        None => Ok(vec![absent("antigravity", ctx)?]),
    }
}

fn environment_rows(ctx: &Ctx, codex: bool) -> Result<Vec<Row>, Refusal> {
    let mut rows = Vec::new();
    if let Some(ambient) = paths::env_truthy(URL_KEY)? {
        let normalised = url::validated(&ambient)?.unwrap_or_else(|()| ambient.clone());
        if normalised != ctx.url {
            let how = if [FILE_KEY, TOKEN_KEY]
                .iter()
                .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
            {
                format!("Unset {URL_KEY}, {FILE_KEY} and {TOKEN_KEY} there")
            } else {
                format!("Unset it or set it to {}", ctx.url)
            };
            rows.push(manual(
                "environment",
                "process",
                None,
                Some(URL_KEY),
                format!(
                    "this shell sets {URL_KEY}={}: sessions started from it, and the plugin hooks, may take it over the registrations. {how}",
                    url::shown(&ambient)?
                ),
            )?);
        }
    }
    rows.extend(windows_environment_rows(ctx, codex)?);
    Ok(rows)
}

/// The User-scope variables, with `%NAME%` in a value filled in where the
/// registry says that Windows does that.
pub(super) fn user_variables(
    backend: &dyn super::user_env::Backend,
) -> Result<(Held, [Option<super::user_env::Value>; 3]), String> {
    let mut found = [None, None, None];
    for (slot, name) in found.iter_mut().zip([URL_KEY, FILE_KEY, TOKEN_KEY]) {
        *slot = backend.user(name)?.filter(|value| !value.data.is_empty());
    }
    let text = |value: &Option<super::user_env::Value>| value.as_ref().map(|v| v.filled());
    let held = Held::new(
        text(&found[0]).as_deref(),
        text(&found[1]).as_deref(),
        text(&found[2]).as_deref(),
    );
    Ok((held, found))
}

/// The apps that pass on what Windows gives them. Codex does so only for the
/// names in `env_vars`, and Claude Desktop never.
const FROM_WINDOWS: [&str; 3] = ["claude-code", "gemini", "antigravity"];

/// Why an app without a login in its entry would send one that is set in Windows
/// to the bank at the typed address, which asks for none.
fn windows_login(ctx: &Ctx) -> Option<String> {
    let backend = super::user_env::backend();
    [FILE_KEY, TOKEN_KEY].into_iter().find_map(|name| {
        let user = backend.user(name).transpose();
        let value = user.or_else(|| backend.machine(name).transpose())?;
        match value {
            Ok(value) if value.data.is_empty() => None,
            Ok(_) => Some(format!(
                "{} asks for no login, and the Windows settings name one that would go along. Take {name} out there, then run connect again",
                ctx.url
            )),
            Err(cause) => Some(format!(
                "the Windows settings could not be read ({cause}), and a login there would go along. When that is solved, run connect again"
            )),
        }
    })
}

/// Why an app would send a login to the bank at the typed address when that one
/// asks for none: its entry then names no login, and the app takes one that is
/// set somewhere else.
pub(super) fn inherited(ctx: &Ctx) -> BTreeMap<&'static str, String> {
    let mut found = BTreeMap::new();
    if let Some(why) = windows_login(ctx) {
        for client in FROM_WINDOWS {
            found.insert(client, why.clone());
        }
    }
    if let Some(place) = &*ctx.codex_takes_a_login.borrow() {
        found.insert("codex", passes_a_login_on(ctx, place));
    }
    if !found.contains_key("claude-code") {
        let around = ctx.around.borrow();
        let after = Layer::of(&vec![(URL_KEY.to_owned(), J::Str(ctx.url.clone()))]);
        let held_up = around.over.holds(&around.settings, &after);
        // Settings that change name no login after that.
        let stay = around.fixed.is_some() || held_up.is_some();
        let left = if stay { around.settings.clone() } else { after };
        let first = held_up.filter(|_| left.has_login());
        if let Some(why) = first.or_else(|| claude_would_send(ctx, &around.over, &left)) {
            found.insert("claude-code", why);
        }
    }
    found
}

/// Why Codex would send a login that `env_vars` in `place` names.
pub(super) fn passes_a_login_on(ctx: &Ctx, place: &str) -> String {
    format!(
        "{} asks for no login, and `env_vars` in {place} names one that Codex would pass on. Take {FILE_KEY} and {TOKEN_KEY} out of `env_vars`, then run connect again",
        ctx.url
    )
}

/// The Windows variables that every new process inherits, when they name
/// another address: one sentence, because `connect` never changes them. A value
/// of the user counts before the one of the whole computer.
pub(super) fn windows_environment_rows(ctx: &Ctx, codex: bool) -> Result<Vec<Row>, Refusal> {
    // Its entry names its address, and nothing else is looked at for it.
    if ctx.clients == ["antigravity"] {
        return Ok(Vec::new());
    }
    let backend = super::user_env::backend();
    let named = [
        ("user", "of this user"),
        ("machine", "for the whole computer"),
    ]
    .into_iter()
    .find_map(|(place, whose)| {
        let read = if place == "user" {
            backend.user(URL_KEY)
        } else {
            backend.machine(URL_KEY)
        };
        match read {
            Ok(value) => {
                let value = value.filter(|value| !value.data.is_empty())?;
                Some((place, whose, Ok(value.filled())))
            }
            Err(cause) => Some((place, whose, Err(cause))),
        }
    });
    let Some((place, whose, value)) = named else {
        return Ok(Vec::new());
    };
    let detail = match value {
        Err(cause) => format!(
            "the Windows settings {whose} could not be read ({cause}). The connected apps do not need them; if {URL_KEY} is set there, look at its address"
        ),
        Ok(value) => {
            if url::validated(&value)?.unwrap_or_else(|()| value.clone()) == ctx.url {
                return Ok(Vec::new());
            }
            let hooks = if codex {
                ". If Codex then starts without its briefing, run `pseudolife-mcp update --clients-only` and approve its hooks once"
            } else {
                ""
            };
            format!(
                "the Windows settings {whose} name another address: {URL_KEY}={}. The connected apps do not need them, and connect leaves them as they are. If you change them, change the address and its login together{hooks}",
                url::shown(&value)?
            )
        }
    };
    Ok(vec![manual(
        "environment",
        place,
        None,
        Some(URL_KEY),
        detail,
    )?])
}

/// `all`, or a list of every client from before Google Antigravity was one.
pub(super) fn every_client(selected: &[&str]) -> bool {
    super::CLIENTS
        .iter()
        .all(|client| *client == "antigravity" || selected.contains(client))
}

/// Discovery; `codex` holds the Codex rows, read asynchronously from Codex's
/// app-server (`super::codex::rows`), in their place in the plan.
pub(super) fn discover(ctx: &Ctx, codex: Vec<Row>) -> Result<Vec<Row>, Refusal> {
    let mut rows = Vec::new();
    let with_codex = codex.iter().any(|row| row.state != "absent");
    if ctx.clients.contains(&"claude-code") {
        rows.extend(claude_rows(ctx)?);
    }
    if ctx.clients.contains(&"codex") {
        rows.extend(codex);
    }
    if ctx.clients.contains(&"claude-desktop") {
        rows.extend(desktop_rows(ctx)?);
    }
    if ctx.clients.contains(&"gemini") {
        rows.extend(gemini_rows(ctx)?);
    }
    if ctx.clients.contains(&"antigravity") {
        rows.extend(antigravity_rows(ctx)?);
    }
    rows.extend(environment_rows(ctx, with_codex)?);
    if every_client(&ctx.clients) {
        rows.extend(super::schedule::rows(ctx)?);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_the_four_older_clients_still_covers_the_schedules() {
        let four = ["claude-code", "codex", "claude-desktop", "gemini"];
        assert!(every_client(&four));
        assert!(every_client(&super::super::CLIENTS));
        assert!(!every_client(&four[..3]));
        assert!(!every_client(&[
            "antigravity",
            "codex",
            "gemini",
            "claude-code"
        ]));
    }

    #[test]
    fn the_legacy_desktop_note_names_the_installer_step() {
        // For a bank on another computer the run must name that bank: a plain
        // rerun would set up a daemon here.
        let note = legacy_desktop_note(&desktop_install_command(
            true,
            "https://bank.example.com",
            None,
        ));
        assert!(
            note.contains(
                "ops/install.sh --client claude-desktop --daemon-url https://bank.example.com"
            ) && note.contains(
                "ops\\install.ps1 -Client claude-desktop -DaemonUrl https://bank.example.com"
            ),
            "{note}"
        );
        assert!(!note.contains("register_claude_desktop.py"), "{note}");
    }

    #[test]
    fn the_desktop_install_command_selects_the_native_client_and_carries_the_credential() {
        const HEAD: &str = "rerun the native installer for Claude Desktop: PSEUDOLIFE_SHIM_ENGINE=native ops/install.sh --client claude-desktop";
        const WIN: &str = " (Windows: $env:PSEUDOLIFE_SHIM_ENGINE='native'; ops\\install.ps1 -Client claude-desktop";
        // The installer's own defaults: the short command.
        assert_eq!(
            desktop_install_command(false, "http://127.0.0.1:8765", None),
            format!("{HEAD}{WIN})")
        );
        // A remote daemon: its URL and token file.
        let remote =
            desktop_install_command(true, "http://10.0.0.5:8765", Some("/t/desktop.token"));
        assert_eq!(
            remote,
            format!(
                "{HEAD} --daemon-url http://10.0.0.5:8765 --token-file /t/desktop.token{WIN} -DaemonUrl http://10.0.0.5:8765 -TokenFile /t/desktop.token)"
            )
        );
        assert!(!remote.contains(".py"), "{remote}");
        // A remote daemon whose token file connect was not given.
        assert_eq!(
            desktop_install_command(true, "http://10.0.0.5:8765", None),
            format!(
                "{HEAD} --daemon-url http://10.0.0.5:8765 --token-file <token file>{WIN} -DaemonUrl http://10.0.0.5:8765 -TokenFile <token file>)"
            )
        );
    }

    #[test]
    fn the_desktop_install_command_keeps_a_local_daemon_the_installer_would_not_choose() {
        const HEAD: &str = "rerun the native installer for Claude Desktop: PSEUDOLIFE_SHIM_ENGINE=native ops/install.sh --client claude-desktop";
        const WIN: &str = " (Windows: $env:PSEUDOLIFE_SHIM_ENGINE='native'; ops\\install.ps1 -Client claude-desktop";
        // A local daemon on a port the installer would not use.
        assert_eq!(
            desktop_install_command(false, "http://127.0.0.1:9000", None),
            format!(
                "{HEAD} --daemon-url http://127.0.0.1:9000{WIN} -DaemonUrl http://127.0.0.1:9000)"
            )
        );
        // An SSH tunnel to a remote daemon: loopback URL plus a token file is client-only.
        assert_eq!(
            desktop_install_command(false, "http://127.0.0.1:9000", Some("/home/u/t.token")),
            format!(
                "{HEAD} --daemon-url http://127.0.0.1:9000 --token-file /home/u/t.token --client-only{WIN} -DaemonUrl http://127.0.0.1:9000 -TokenFile /home/u/t.token -ClientOnly)"
            )
        );
        // The default URL with a token file is still a tunnel, not the installer's own daemon.
        assert!(
            desktop_install_command(false, "http://127.0.0.1:8765", Some("/t/t.token")).contains(
                "--daemon-url http://127.0.0.1:8765 --token-file /t/t.token --client-only"
            )
        );
    }

    #[test]
    fn the_desktop_install_command_quotes_a_path_for_each_shell() {
        let command = desktop_install_command(
            true,
            "http://10.0.0.5:8765",
            Some(r"C:\Users\<user>\My Tokens\it's.token"),
        );
        assert!(
            command.contains(r#"--token-file 'C:\Users\<user>\My Tokens\it'"'"'s.token'"#),
            "{command}"
        );
        assert!(
            command.contains(r"-TokenFile 'C:\Users\<user>\My Tokens\it''s.token'"),
            "{command}"
        );
        assert_eq!(sh_word("/plain/path.token"), "/plain/path.token");
        assert_eq!(ps_word(r"C:\plain\path.token"), r"C:\plain\path.token");
    }
}
