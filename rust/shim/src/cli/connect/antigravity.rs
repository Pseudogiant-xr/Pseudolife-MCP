//! The Google Antigravity row of `connect`.
//!
//! Antigravity saves `~/.gemini/config/mcp_config.json` itself, so its entry
//! is not one of the all-or-nothing writes: it is written last, once every
//! other registration stands, and its own failure is reported like the other
//! late steps. A rollback of the others therefore never meets a write made
//! here, and trouble here never undoes them.
//!
//! Only an entry this product wrote is moved (`installer::antigravity`
//! decides that, from its exact shape and a private receipt). Its address and
//! token file change in one write, and a published token file is never
//! changed: if Antigravity saves an older copy of its configuration
//! afterwards, the pair that returns is still a true one.
use super::discover::{self, Ctx, Row};
use super::{Cred, DEFAULT_URL, FILE_KEY, Refusal, SERVER, URL_KEY, check_token_file, paths, url};
use crate::cli::installer::antigravity::{
    Entry, Pair, classify, connect_command, local_token_base, read_token, record,
    rewritten_in_place, settings,
};
use crate::cli::installer::codex_config::retry_sharing;
use crate::runtime::registrations::{
    check_antigravity_recovery, json_bytes, settled_antigravity, write_antigravity,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) const CLIENT: &str = "antigravity";
/// How often a save by Antigravity during the write is merged before the
/// step gives up: each retry needs another save within the same moment.
const ATTEMPTS: usize = 3;

/// What an applying run writes, and the entry it was decided for.
pub(super) struct Plan {
    config: PathBuf,
    layout: crate::runtime::Layout,
    entry: Value,
    /// The pair the entry names now, if it names one.
    old: Option<Pair>,
    pair: Pair,
    /// The token file as this run was given it or found it.
    source: Option<PathBuf>,
    /// The token file is another client's, or one the installers rewrite in
    /// place. The entry gets a private copy, because one that named the file
    /// would send a later bank's token to this one.
    copied: bool,
    /// The copy, until the bank has accepted its token. Dropping the plan
    /// removes it; after that a printed command or the entry may name it.
    copy: Option<crate::setup::files::PrivateEdit>,
    /// Other registrations send the copied file to the target too.
    shared: bool,
    /// The bank accepted what `pair` names, and this is the token.
    accepted: Option<Option<String>>,
}

impl Drop for Plan {
    fn drop(&mut self) {
        if let Some(copy) = &mut self.copy {
            let _ = copy.rollback();
        }
    }
}

/// What the other clients' registrations say, before and after this run.
struct Others<'a>(Vec<&'a Row>);

impl<'a> Others<'a> {
    fn of(rows: &'a [Row]) -> Self {
        Self(
            rows.iter()
                .filter(|row| {
                    row.client != CLIENT
                        && row.place == "registration"
                        && matches!(row.state, "current" | "change")
                })
                .collect(),
        )
    }

    /// A setting this run changes, as the registration names it before that.
    fn changed(row: &Row, key: &str) -> Option<Option<String>> {
        row.changes
            .iter()
            .find(|(changed, _, _)| changed == key)
            .map(|(_, old, _)| old.clone())
    }

    /// The address a registration names before this run.
    fn address(ctx: &Ctx, row: &Row) -> String {
        Self::changed(row, URL_KEY).map_or_else(
            || ctx.url.clone(),
            |old| old.unwrap_or_else(|| DEFAULT_URL.to_owned()),
        )
    }

    /// The token file a registration sends to the target, spelled as our
    /// entry has to name it. A relative one means something else to each
    /// program, so it is nobody else's to use.
    fn file(row: &Row) -> Option<PathBuf> {
        match &row.credential {
            Some(Some(Cred::File(file))) => spelled_out(file),
            _ => None,
        }
    }

    /// Whether this run moves a registration away from `address`.
    fn leave(&self, ctx: &Ctx, address: &str) -> Result<bool, Refusal> {
        for row in &self.0 {
            if same_address(&Self::address(ctx, row), address)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a registration names exactly this address and token file.
    fn name(&self, ctx: &Ctx, pair: &Pair) -> Result<bool, Refusal> {
        for row in &self.0 {
            let file = Self::changed(row, FILE_KEY).map_or_else(
                || Self::file(row),
                |old| old.as_deref().and_then(spelled_out),
            );
            if file.is_some()
                && file == pair.file
                && same_address(&Self::address(ctx, row), &pair.url)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a registration sends this token file to the target.
    fn send(&self, file: &Path) -> bool {
        self.0
            .iter()
            .any(|row| Self::file(row).as_deref() == Some(file))
    }

    /// The token file this machine uses at the target, when every other
    /// registration sends the same token there: one nobody rewrites, if there
    /// is one.
    fn shared(&self, config: &Path) -> Option<PathBuf> {
        let mut files = Vec::new();
        for row in &self.0 {
            files.push(Self::file(row)?);
        }
        let first = files.first()?;
        if files.iter().any(|file| file != first) {
            let token = read_token(first)?;
            if !files
                .iter()
                .all(|file| read_token(file).as_ref() == Some(&token))
            {
                return None;
            }
        }
        files.sort_by_key(|file| rewritten_in_place(config, file));
        files.into_iter().next()
    }
}

/// A token file setting as an absolute path, `~` expanded; `None` for a
/// relative one.
fn spelled_out(file: &str) -> Option<PathBuf> {
    if !file.starts_with('~') && !Path::new(file).is_absolute() {
        return None;
    }
    crate::credentials::absolute_expanded(Path::new(file)).ok()
}

/// The command that takes the entry along with what it has. Nothing is
/// remembered between runs: whoever runs it chooses that.
fn as_it_is(ctx: &Ctx) -> String {
    format!("pseudolife-mcp connect {} --client antigravity", ctx.url)
}

/// The same origin. `localhost`, 127.0.0.1 and ::1 stay apart: another
/// program can answer at each of them, and a wrong guess here would send one
/// bank's token to another.
fn same_address(a: &str, b: &str) -> Result<bool, Refusal> {
    let (Ok(a), Ok(b)) = (url::validated(a)?, url::validated(b)?) else {
        return Ok(false);
    };
    Ok(match (reqwest::Url::parse(&a), reqwest::Url::parse(&b)) {
        (Ok(first), Ok(second)) => first.origin() == second.origin(),
        _ => a == b,
    })
}

fn gone(file: &Path) -> bool {
    std::fs::symlink_metadata(file).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Whether an entry that names `file` already has what `given` holds: the
/// same file, or the copy an earlier run took of one the installers rewrite.
/// A file without a usable token holds nothing.
fn holds(config: &Path, given: &Path, file: &Path) -> bool {
    (given == file || rewritten_in_place(config, given))
        && read_token(given).is_some_and(|token| read_token(file) == Some(token))
}

/// Where the token file of a change comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// The user gave it to this run, or no token is needed.
    Given,
    /// The entry's own.
    Own,
    /// Another client's, which nobody chose for this entry. That client may
    /// be set up for another bank later, so the entry gets a copy.
    Borrowed,
}

enum Decision {
    Current,
    Change(Pair, Whose),
    Manual(String),
}

fn decide(
    ctx: &Ctx,
    others: &Others<'_>,
    config: &Path,
    entry: &Entry,
    raw: &Value,
    needs_token: bool,
) -> Result<Decision, Refusal> {
    let given = ctx.token_file.as_ref().map(PathBuf::from);
    // What a message can name: a file that is there, and will hold the same
    // token when somebody follows the message.
    let nameable =
        |file: &&Path| read_token(file).is_some() && !rewritten_in_place(config, file);
    let named = given.as_deref().filter(nameable);
    let change = |file: Option<PathBuf>, whose: Whose| {
        Decision::Change(
            Pair {
                url: ctx.url.clone(),
                file,
            },
            whose,
        )
    };
    // An entry that never named a token file takes the one this machine's
    // other registrations use at the target. For a bank on this machine
    // `update` decides that: it can read this client's own token there.
    let without_file = || match &given {
        Some(file) => change(Some(file.clone()), Whose::Given),
        None if !needs_token => change(None, Whose::Given),
        None if !ctx.remote => Decision::Manual(format!(
            "it names no token file. `pseudolife-mcp update --clients-only` gives it this machine's; or name one: {}",
            connect_command(&ctx.url, None)
        )),
        None => match others.shared(config) {
            Some(file) => change(Some(file), Whose::Borrowed),
            None => Decision::Manual(format!(
                "it names no token file, and the other registrations here share none to use. Give it one: {}",
                connect_command(&ctx.url, None)
            )),
        },
    };
    Ok(match entry {
        Entry::Absent => Decision::Current,
        Entry::Guide => without_file(),
        Entry::Installed(pair) => {
            let here = pair.url == ctx.url;
            let moved = match &ctx.leaving {
                Some(leaving) => same_address(leaving, &pair.url)?,
                None => others.0.is_empty(),
            };
            if !here && !ctx.antigravity_named && !moved && !others.leave(ctx, &pair.url)? {
                return Ok(Decision::Manual(format!(
                    "it names {}, which no other registration here names, so it stays there. To move it too: {}{}",
                    pair.url,
                    connect_command(&ctx.url, named),
                    if named.is_some() || pair.file.is_none() {
                        String::new()
                    } else {
                        // Its token is for the bank it names. Only the user
                        // knows whether that bank is the one that moved.
                        format!(
                            ". If the bank it names is the one that moved: {}, which sends the entry's own token to {}",
                            as_it_is(ctx),
                            ctx.url
                        )
                    }
                )));
            }
            match (&given, &pair.file) {
                (Some(given), Some(file)) if here && holds(config, given, file) => {
                    Decision::Current
                }
                (Some(given), _) => change(Some(given.clone()), Whose::Given),
                (None, Some(file)) => {
                    if gone(file) {
                        Decision::Manual(format!(
                            "its token file {} is missing. Give it another: {}",
                            file.display(),
                            connect_command(&ctx.url, None)
                        ))
                    } else if here {
                        Decision::Current
                    } else if rewritten_in_place(config, file) && !others.send(file) {
                        Decision::Manual(format!(
                            "its token file {} is one the installers rewrite, and no other registration here sends it to this bank, so it was not used. To move the entry: {}",
                            file.display(),
                            connect_command(&ctx.url, None)
                        ))
                    } else {
                        change(Some(file.clone()), Whose::Own)
                    }
                }
                (None, None) if here && !needs_token => Decision::Current,
                (None, None) => without_file(),
            }
        }
        Entry::Unproven(pair) => {
            let here = pair.url == ctx.url;
            if here
                && match (&given, &pair.file) {
                    (None, _) => true,
                    (Some(given), Some(file)) => holds(config, given, file),
                    (Some(_), None) => false,
                }
            {
                Decision::Current
            } else if ctx.antigravity_named && given.is_some() {
                change(given.clone(), Whose::Given)
            } else if others.name(ctx, pair)? {
                // Completed by hand with this machine's own connection: the
                // file is the one another registration already sends.
                match &given {
                    Some(given) => change(Some(given.clone()), Whose::Given),
                    None => change(pair.file.clone(), Whose::Borrowed),
                }
            } else {
                // Its file is opened only when another client sends it.
                let known = pair
                    .file
                    .as_deref()
                    .filter(|file| others.send(file))
                    .filter(nameable);
                Decision::Manual(format!(
                    "it was not written by the installer, so its token file was not used. If it should use this bank: {}",
                    connect_command(&ctx.url, named.or(known))
                ))
            }
        }
        Entry::Custom => {
            let env = raw.get("env").and_then(Value::as_object);
            let text = |key: &str| env.and_then(|env| env.get(key)).and_then(Value::as_str);
            let here = text(URL_KEY) == Some(ctx.url.as_str())
                && given
                    .as_deref()
                    .is_none_or(|given| text(FILE_KEY).map(Path::new) == Some(given));
            if here {
                Decision::Current
            } else {
                Decision::Manual(format!(
                    "a customised entry, left as it is. Set its {URL_KEY} to {} and its {FILE_KEY} to a file holding a token of that bank, both together; or remove the entry and rerun the installer with --client antigravity",
                    ctx.url
                ))
            }
        }
    })
}

/// The entry of `data`, `Null` when there is none.
fn entry_of(data: &Value) -> Value {
    data.get("mcpServers")
        .and_then(|servers| servers.get(SERVER))
        .cloned()
        .unwrap_or(Value::Null)
}

fn read(config: &Path) -> Result<(Vec<u8>, Value), String> {
    let bytes = crate::setup::files::read_config(config)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok((bytes, Value::Object(serde_json::Map::new())));
    }
    let data = json_bytes(&bytes)?;
    if !data.is_object() || data.get("mcpServers").is_some_and(|v| !v.is_object()) {
        return Err("it is not a JSON object with an mcpServers object".to_owned());
    }
    Ok((bytes, data))
}

/// Antigravity's row, or none on a machine without Antigravity. `rows` are
/// the other clients' rows. Nothing is written, not even a lock.
pub(super) fn row(ctx: &Ctx, rows: &[Row], needs_token: bool) -> Result<Option<Row>, Refusal> {
    if !ctx.clients.contains(&CLIENT) {
        return Ok(None);
    }
    let config = paths::antigravity_config()?;
    let installed = config.parent().is_some_and(Path::is_dir);
    if !installed && !ctx.antigravity_named {
        return Ok(None);
    }
    if !installed {
        return discover::absent(CLIENT, ctx).map(Some);
    }
    let manual = |detail: String| {
        discover::manual(CLIENT, "registration", Some(&config), Some(SERVER), detail).map(Some)
    };
    let Some(layout) = &ctx.layout else {
        return manual(
            "the shim launcher's location could not be determined; rerun the installer".to_owned(),
        );
    };
    if let Err(cause) = settled_antigravity(&config) {
        return manual(cause);
    }
    let raw = match read(&config) {
        Ok((_, data)) => entry_of(&data),
        Err(cause) => {
            return manual(format!(
                "the file could not be read ({cause}); repair it and run connect again"
            ));
        }
    };
    let entry = classify((!raw.is_null()).then_some(&raw), &config, &layout.launcher);
    if matches!(entry, Entry::Absent) {
        return discover::absent(CLIENT, ctx).map(Some);
    }
    let others = Others::of(rows);
    let (state, plan) = match decide(ctx, &others, &config, &entry, &raw, needs_token)? {
        Decision::Manual(detail) => return manual(detail),
        Decision::Current => ("current", None),
        Decision::Change(pair, whose) => ("change", Some((pair, whose))),
    };
    let mut found = discover::row(CLIENT, "registration", Some(&config), Some(SERVER), state)?;
    let Some((pair, whose)) = plan else {
        return Ok(Some(found));
    };
    let old = |key: &str| raw["env"][key].as_str().map(str::to_owned);
    let file = pair.file.as_deref().map(paths::show).transpose()?;
    if old(URL_KEY).as_deref() != Some(pair.url.as_str()) {
        let shown = old(URL_KEY).as_deref().map(url::shown).transpose()?;
        found
            .changes
            .push((URL_KEY.to_owned(), shown, Some(pair.url.clone())));
    }
    let copy = pair
        .file
        .as_deref()
        .is_some_and(|file| whose == Whose::Borrowed || rewritten_in_place(&config, file));
    if old(FILE_KEY) != file || copy {
        let shown = file.as_ref().map(|file| {
            if copy {
                format!("a private copy of {file}")
            } else {
                file.clone()
            }
        });
        found
            .changes
            .push((FILE_KEY.to_owned(), old(FILE_KEY), shown));
    }
    if whose == Whose::Borrowed {
        found.notes.push(
            "uses the other clients' token, so the bank sees it as the same principal".to_owned(),
        );
    }
    let shared = pair.file.as_deref().is_some_and(|file| others.send(file));
    // Its token is always asked about apart, as it was read once
    // (`check_antigravity`), also when another client uses the same file.
    found.credential = file.is_none().then_some(None);
    found.antigravity = Some(Plan {
        config,
        layout: crate::runtime::Layout {
            root: layout.root.clone(),
            launcher: layout.launcher.clone(),
            user_bin: None,
            user_path: false,
        },
        entry: raw,
        old: match entry {
            Entry::Installed(pair) | Entry::Unproven(pair) => Some(pair),
            _ => None,
        },
        source: pair.file.clone(),
        pair,
        copied: copy,
        copy: None,
        shared,
        accepted: None,
    });
    Ok(Some(found))
}

impl Plan {
    /// Whether there is a token file to ask the target about.
    pub(super) fn has_token(&self) -> bool {
        self.pair.file.is_some()
    }

    /// Its token file and the token in it.
    pub(super) fn token(&self) -> Result<(String, String), String> {
        let file = self
            .pair
            .file
            .as_deref()
            .and_then(Path::to_str)
            .ok_or("its token file's name is not Unicode")?;
        let token =
            check_token_file(file).map_err(|cause| format!("token file {file}: {cause}"))?;
        if token.contains('\u{7f}') {
            return Err(format!(
                "token file {file} contains a DEL control character"
            ));
        }
        Ok((file.to_owned(), token))
    }

    /// Take the private copy of a file others may rewrite, before the token
    /// is checked: the check and the write then use the same bytes, whatever
    /// happens to that file.
    pub(super) fn stage(&mut self) -> Result<(), String> {
        if !self.copied {
            return Ok(());
        }
        let (_, token) = self.token()?;
        let path = local_token_base(&self.config)?
            .with_extension(format!("{}.token", uuid::Uuid::new_v4()));
        let mut copy = crate::setup::files::PrivateEdit::prepare(&path, token.into_bytes())
            .map_err(|error| error.to_string())?;
        let committed = copy.commit_missing();
        self.copy = Some(copy);
        committed.map_err(|error| error.to_string())?;
        self.pair.file = Some(path);
        Ok(())
    }

    /// The bank accepted `token`. From here on the pair is fixed: its file
    /// stays, and whatever this run prints or writes names that file. For a
    /// copy, the other clients must have been checked with the same token.
    pub(super) fn accept(&mut self, token: Option<&str>) -> Result<(), String> {
        if self.copied
            && self.shared
            && self.source.as_deref().and_then(read_token).as_deref() != token
        {
            return Err(
                "the token file it shares with the other clients changed during the check"
                    .to_owned(),
            );
        }
        self.copy = None;
        self.accepted = Some(token.map(str::to_owned));
        Ok(())
    }

    /// Why the entry was left, with where it stays and what finishes it.
    pub(super) fn left(&self, ctx: &Ctx, cause: &str) -> String {
        let stays = self.old.as_ref().map_or_else(
            || "still names no bank".to_owned(),
            |old| format!("still names {}", old.url),
        );
        format!(
            "Google Antigravity was not re-pointed and {stays} ({cause}). To finish it: {}",
            self.command(ctx)
        )
    }

    /// The command that writes this pair in a later run. It names the file
    /// with the token the bank accepted: the entry, or the file that token
    /// came from, may hold another bank's by then. Without an accepted token,
    /// or when that file holds another one now, it asks for a new one.
    pub(super) fn command(&self, ctx: &Ctx) -> String {
        match (&self.accepted, &self.pair.file) {
            (Some(_), None) => as_it_is(ctx),
            (Some(token), Some(file)) if read_token(file) == *token => {
                connect_command(&ctx.url, Some(file))
            }
            _ => connect_command(&ctx.url, None),
        }
    }

    /// Why the entry this run wrote is not what it left, or `None`, read
    /// again at the end of the run.
    pub(super) fn disturbed(&self, ctx: &Ctx) -> Option<String> {
        let file = self.config.display();
        let why = match settled_antigravity(&self.config).and_then(|()| read(&self.config)) {
            Err(cause) => format!("{file} cannot be used now ({cause})"),
            Ok((_, data)) => {
                let entry = entry_of(&data);
                if entry == self.written() {
                    let accepted = self.accepted.iter().flatten().next();
                    match &self.pair.file {
                        Some(named) if read_token(named).as_ref() != accepted => format!(
                            "its token file {} is gone or holds another token. Give it a new one: {}",
                            named.display(),
                            self.command(ctx)
                        ),
                        _ => return None,
                    }
                } else if entry == self.entry {
                    format!(
                        "it is the earlier entry again. To put this bank's back: {}",
                        self.command(ctx)
                    )
                } else if entry.is_null() {
                    "it is gone. To have it again, rerun the installer with --client antigravity"
                        .to_owned()
                } else {
                    format!(
                        "something wrote another one. connect leaves an entry with settings of its own alone: check its command, address, token file and settings such as disabled in {file}"
                    )
                }
            }
        };
        Some(format!(
            "Google Antigravity's entry was written and is not as this run left it: {why}"
        ))
    }

    /// Write the pair. `verified` is the token the target accepted, for an
    /// entry that names a token file. Returns the backup.
    pub(super) fn apply(&self, verified: Option<&str>) -> Result<PathBuf, String> {
        self.apply_with(verified, || {})
    }

    /// The entry as this step writes it.
    fn written(&self) -> Value {
        let mut entry = self.entry.clone();
        entry["env"] = settings(&self.pair);
        entry
    }

    /// Whether the configuration still holds exactly that entry.
    fn stands(&self) -> bool {
        read(&self.config).is_ok_and(|(_, data)| entry_of(&data) == self.written())
    }

    fn apply_with(
        &self,
        verified: Option<&str>,
        mut before_write: impl FnMut(),
    ) -> Result<PathBuf, String> {
        // The order of the installer's own step: setup lock, recovery,
        // read, decide, update lock, receipt, write.
        let _setup = crate::setup::files::TransactionLock::acquire_for(&self.config, "Antigravity")
            .map_err(|error| error.to_string())?;
        check_antigravity_recovery(&self.config)?;
        let _update = crate::runtime::UpdateLock::acquire(&self.layout)?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (before, mut data) = read(&self.config)?;
            if entry_of(&data) != self.entry {
                return Err("its entry changed after the plan was shown".to_owned());
            }
            if let Some(verified) = verified
                && self.token()?.1 != verified
            {
                return Err("its token file changed after it was checked".to_owned());
            }
            data["mcpServers"][SERVER] = self.written();
            let after = serde_json::to_vec_pretty(&data).map_err(|error| error.to_string())?;
            // The receipt comes before the entry.
            record(&self.config, &self.pair)?;
            before_write();
            let cause = match retry_sharing(|| {
                check_antigravity_recovery(&self.config)?;
                write_antigravity(&self.config, &before, &after)
            }) {
                Ok(backup) => {
                    return if self.stands() {
                        Ok(backup)
                    } else {
                        Err("Antigravity saved another entry right after the write".to_owned())
                    };
                }
                Err(cause) => cause,
            };
            // Antigravity saved the file in between and its save stands: put
            // the pair into that newer file. Anything else is reported.
            let saved = check_antigravity_recovery(&self.config).is_ok()
                && read(&self.config).is_ok_and(|(now, _)| now != before && now != after);
            if !saved || attempt >= ATTEMPTS {
                return Err(cause);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OLD: &str = "http://127.0.0.1:9";
    const NEW: &str = "http://127.0.0.1:10";

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
            let root = paths::strip_verbatim(root)
                .join(format!("connect-ag-unit-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(root.join(".gemini").join("config")).unwrap();
            Self(root)
        }
        fn plan(&self) -> Plan {
            let launcher = self.0.join("pseudolife-mcp");
            let file = Some(self.0.join("t.token"));
            let old = Pair {
                url: OLD.into(),
                file: file.clone(),
            };
            let entry = json!({"command": launcher, "args": [], "env": settings(&old)});
            let config = self
                .0
                .join(".gemini")
                .join("config")
                .join("mcp_config.json");
            std::fs::write(&config, json!({"mcpServers": {SERVER: entry}}).to_string()).unwrap();
            Plan {
                config,
                layout: crate::runtime::Layout {
                    root: self.0.join("runtimes"),
                    launcher,
                    user_bin: None,
                    user_path: false,
                },
                entry,
                old: Some(old),
                pair: Pair {
                    url: NEW.into(),
                    file,
                },
                source: None,
                copied: false,
                copy: None,
                shared: false,
                accepted: Some(None),
            }
        }
    }

    fn save(config: &Path, edit: impl Fn(&mut Value)) {
        let mut data: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
        edit(&mut data);
        std::fs::write(config, data.to_string()).unwrap();
    }

    /// Antigravity saves between this step's last read and its write.
    #[test]
    fn a_save_during_the_write_is_merged_and_an_edited_entry_wins() {
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let config = plan.config.clone();
        let mut saves = 0;
        plan.apply_with(None, || {
            saves += 1;
            if saves == 1 {
                save(&config, |data| {
                    data["mcpServers"]["late"] = json!({"command": "late"});
                });
            }
        })
        .unwrap();
        assert_eq!(saves, 2);
        let (_, data) = read(&plan.config).unwrap();
        assert_eq!(data["mcpServers"]["late"], json!({"command": "late"}));
        assert_eq!(data["mcpServers"][SERVER]["env"], settings(&plan.pair));

        let fixture = Fixture::new();
        let plan = fixture.plan();
        let config = plan.config.clone();
        let error = plan
            .apply_with(None, || {
                save(&config, |data| {
                    data["mcpServers"][SERVER]["args"] = json!(["mine"]);
                });
            })
            .unwrap_err();
        assert!(error.contains("its entry changed"), "{error}");
        let (_, data) = read(&plan.config).unwrap();
        assert_eq!(data["mcpServers"][SERVER]["args"], json!(["mine"]));
        assert_eq!(data["mcpServers"][SERVER]["env"], plan.entry["env"]);

        // A client that never stops saving ends the step, not the machine.
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let config = plan.config.clone();
        let mut saves = 0;
        let error = plan
            .apply_with(None, || {
                saves += 1;
                let now = saves;
                save(&config, |data| data["n"] = json!(now));
            })
            .unwrap_err();
        assert_eq!(saves, ATTEMPTS);
        assert!(error.contains("changed during the edit"), "{error}");
        let (_, data) = read(&plan.config).unwrap();
        assert_eq!(entry_of(&data), plan.entry);
        check_antigravity_recovery(&plan.config).unwrap();
    }

    #[test]
    fn another_setup_or_update_is_not_waited_for() {
        let fixture = Fixture::new();
        let plan = fixture.plan();
        let before = std::fs::read(&plan.config).unwrap();
        let held =
            crate::setup::files::TransactionLock::acquire_for(&plan.config, "Antigravity").unwrap();
        assert!(plan.apply(None).unwrap_err().contains("in progress"));
        drop(held);
        let held = crate::runtime::UpdateLock::acquire(&plan.layout).unwrap();
        assert!(plan.apply(None).unwrap_err().contains("update is running"));
        drop(held);
        assert_eq!(std::fs::read(&plan.config).unwrap(), before);
        plan.apply(None).unwrap();
    }

    #[test]
    fn a_copy_goes_with_its_plan_until_something_may_name_it() {
        let fixture = Fixture::new();
        let folder = fixture.0.join(".pseudolife-mcp");
        let shared = folder.join("claude-code.token");
        let copies = || {
            std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .filter(|item| {
                    item.file_name()
                        .to_string_lossy()
                        .contains("antigravity-local.")
                })
                .count()
        };
        let staged = || {
            let mut plan = fixture.plan();
            plan.pair.file = Some(shared.clone());
            plan.copied = true;
            plan.stage().unwrap();
            assert!(plan.pair.file.as_deref() != Some(shared.as_path()));
            plan
        };
        crate::cli::connect::files::write_token_file(&shared, b"one")
            .unwrap_or_else(|_| panic!("the token file could not be written"));
        let plan = staged();
        assert_eq!(copies(), 1);
        drop(plan);
        assert_eq!(copies(), 0);
        // Once the bank has accepted it, a command or the entry may name it.
        let mut plan = staged();
        plan.accept(Some("one")).unwrap();
        drop(plan);
        assert_eq!(copies(), 1);
    }

    #[test]
    fn a_copy_is_accepted_only_as_the_other_clients_were_checked() {
        let fixture = Fixture::new();
        let shared = fixture.0.join(".pseudolife-mcp").join("claude-code.token");
        crate::cli::connect::files::write_token_file(&shared, b"one")
            .unwrap_or_else(|_| panic!("the token file could not be written"));
        let mut plan = fixture.plan();
        plan.source = Some(shared.clone());
        plan.pair.file = Some(shared.clone());
        (plan.copied, plan.shared, plan.accepted) = (true, true, None);
        plan.stage().unwrap();
        std::fs::write(&shared, "two").unwrap();
        assert!(plan.accept(Some("one")).unwrap_err().contains("changed"));
        assert!(plan.accepted.is_none());
        std::fs::write(&shared, "one").unwrap();
        plan.accept(Some("one")).unwrap();
    }

    #[test]
    fn a_token_file_setting_is_named_in_full_or_not_at_all() {
        let home = crate::credentials::absolute_expanded(Path::new("~")).unwrap();
        assert_eq!(spelled_out("~/t.token"), Some(home.join("t.token")));
        assert_eq!(spelled_out("t.token"), None);
        let full = home.join("t.token");
        assert_eq!(spelled_out(full.to_str().unwrap()), Some(full));
    }

    #[test]
    fn addresses_compare_as_origins() {
        for (a, b, same) in [
            // Another program can hold the port at each of these.
            ("http://127.0.0.1:8765", "http://localhost:8765", false),
            ("http://127.0.0.1:8765", "http://[::1]:8765", false),
            ("http://127.0.0.1:8765", "http://127.0.0.1:8766", false),
            (
                "http://Bank.example.com:80",
                "http://bank.example.com",
                true,
            ),
            ("http://bank.example.com", "https://bank.example.com", false),
            ("http://127.0.0.1:8765", "http://10.0.0.7:8765", false),
            ("not an address", "not an address", false),
        ] {
            assert_eq!(same_address(a, b).unwrap(), same, "{a} {b}");
        }
    }
}
