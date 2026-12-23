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
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
    /// The entry keeps the token file it names, which no other registration
    /// uses: the target is asked about it apart from the others.
    pub own: bool,
    /// The token file is one the installers rewrite in place, for another
    /// client or a later bank. The entry gets a private copy, because one
    /// that named the file would send the next bank's token to this one.
    copy: bool,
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

    /// A setting as the registration names it before this run.
    fn before(row: &Row, key: &str, after: Option<&str>) -> Option<String> {
        match row.changes.iter().find(|(changed, _, _)| changed == key) {
            Some((_, old, _)) => old.clone(),
            None => after.map(str::to_owned),
        }
    }

    fn file(row: &Row) -> Option<&str> {
        match &row.credential {
            Some(Some(Cred::File(file))) => Some(file),
            _ => None,
        }
    }

    /// Whether this run moves a registration away from `address`.
    fn leave(&self, ctx: &Ctx, address: &str) -> Result<bool, Refusal> {
        for row in &self.0 {
            let old = Self::before(row, URL_KEY, Some(&ctx.url));
            if same_address(old.as_deref().unwrap_or(DEFAULT_URL), address)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a registration names exactly this address and token file.
    fn name(&self, ctx: &Ctx, pair: &Pair) -> Result<bool, Refusal> {
        for row in &self.0 {
            let old = Self::before(row, URL_KEY, Some(&ctx.url));
            let file = Self::before(row, FILE_KEY, Self::file(row));
            if same_address(old.as_deref().unwrap_or(DEFAULT_URL), &pair.url)?
                && file.is_some()
                && file.map(PathBuf::from) == pair.file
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
            .any(|row| Self::file(row).is_some_and(|other| Path::new(other) == file))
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
            let token = check_token_file(first).ok()?;
            if !files
                .iter()
                .all(|file| check_token_file(file).is_ok_and(|other| other == token))
            {
                return None;
            }
        }
        files.sort_by_key(|file| rewritten_in_place(config, Path::new(file)));
        files.first().map(PathBuf::from)
    }
}

/// The same origin, a loopback one in any of its spellings.
fn same_address(a: &str, b: &str) -> Result<bool, Refusal> {
    let (Ok(a), Ok(b)) = (url::validated(a)?, url::validated(b)?) else {
        return Ok(false);
    };
    let (Ok(first), Ok(second)) = (reqwest::Url::parse(&a), reqwest::Url::parse(&b)) else {
        return Ok(a == b);
    };
    Ok(first.origin() == second.origin()
        || (url::is_loopback(&a)?
            && url::is_loopback(&b)?
            && first.scheme() == second.scheme()
            && first.port_or_known_default() == second.port_or_known_default()))
}

/// Where the intent to take the entry from `from` to the address `to` is
/// kept: a private file named by both, so nothing is ever searched for.
fn intent_path(config: &Path, from: &Pair, to: &str) -> Option<PathBuf> {
    let home = config
        .ancestors()
        .nth(3)
        .filter(|home| home.is_absolute())?;
    let name = json!([config, from.url, from.file, to]).to_string();
    let name: String = Sha256::digest(name.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(
        home.join(".pseudolife-mcp")
            .join(format!("antigravity-intent.{name}.owner")),
    )
}

/// The token file an earlier run chose when it set out to take the entry
/// from `from` to `to`; `None` when none did.
fn intended(config: &Path, from: &Pair, to: &str) -> Option<Option<PathBuf>> {
    let held = crate::board::state::read(&intent_path(config, from, to)?, 64 * 1024).ok()?;
    let held: Value = serde_json::from_slice(&held).ok()?;
    Some(held.get("file")?.as_str().map(PathBuf::from))
}

/// Whether an entry that names `file` already has what `given` holds: the
/// same file, or the copy an earlier run took of one the installers rewrite.
fn holds(config: &Path, given: &Path, file: &Path) -> bool {
    given == file
        || (rewritten_in_place(config, given)
            && read_token(given).is_some_and(|token| read_token(file) == Some(token)))
}

enum Decision {
    Current,
    Change(Pair, bool),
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
    let change = |file: Option<PathBuf>, own: bool| {
        Decision::Change(
            Pair {
                url: ctx.url.clone(),
                file,
            },
            own,
        )
    };
    // An entry that never named a token file takes the one this machine's
    // other registrations use at the target. For a bank on this machine
    // `update` decides that: it can read this client's own token there.
    let without_file = || match &given {
        Some(file) => change(Some(file.clone()), false),
        None if !needs_token => change(None, false),
        None if !ctx.remote => Decision::Manual(format!(
            "it names no token file. `pseudolife-mcp update --clients-only` gives it this machine's; or name one: {}",
            connect_command(&ctx.url, None)
        )),
        None => match others.shared(config) {
            Some(file) => change(Some(file), false),
            None => Decision::Manual(format!(
                "it names no token file, and the other registrations here share none to use. Give it one: {}",
                connect_command(&ctx.url, None)
            )),
        },
    };
    // An earlier run set out to take this entry to the target, or to a bank
    // the others now leave, and did not get to it.
    let unfinished = |pair: &Pair| {
        intended(config, pair, &ctx.url).or_else(|| {
            others.0.iter().find_map(|row| {
                let left = Others::before(row, URL_KEY, Some(&ctx.url))?;
                intended(config, pair, &left)
            })
        })
    };
    Ok(match entry {
        Entry::Absent => Decision::Current,
        Entry::Guide => without_file(),
        Entry::Installed(pair) => {
            let here = pair.url == ctx.url;
            let unfinished = unfinished(pair);
            let moved = match &ctx.leaving {
                Some(leaving) => same_address(leaving, &pair.url)?,
                None => others.0.is_empty(),
            };
            if !here
                && !ctx.antigravity_named
                && !moved
                && unfinished.is_none()
                && !others.leave(ctx, &pair.url)?
            {
                return Ok(Decision::Manual(format!(
                    "it names {}, which no other registration here names, so it stays there. To move it too: {}",
                    pair.url,
                    connect_command(&ctx.url, None)
                )));
            }
            // The token file that run chose, if it is still there.
            // One the installers rewrite may hold another bank's token by
            // now: only a client that sends it here vouches for it.
            let chosen = unfinished.flatten().filter(|file| {
                pair.file.as_ref() != Some(file)
                    && file.is_file()
                    && (!rewritten_in_place(config, file) || others.send(file))
            });
            if given.is_none()
                && let Some(file) = chosen
            {
                let own = !others.send(&file);
                return Ok(change(Some(file), own));
            }
            match (&given, &pair.file) {
                (Some(given), Some(file)) if here && holds(config, given, file) => {
                    Decision::Current
                }
                (Some(given), _) => change(Some(given.clone()), false),
                (None, Some(file)) => {
                    if std::fs::symlink_metadata(file)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    {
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
                        change(Some(file.clone()), !others.send(file))
                    }
                }
                (None, None) if here && !needs_token => Decision::Current,
                (None, None) => without_file(),
            }
        }
        Entry::Unproven(pair) => {
            let here = pair.url == ctx.url;
            if here && (given.is_none() || given == pair.file) {
                Decision::Current
            } else if ctx.antigravity_named && given.is_some() {
                change(given.clone(), false)
            } else if others.name(ctx, pair)? {
                // Completed by hand with this machine's own connection: the
                // file is the one another registration already sends.
                change(given.clone().or_else(|| pair.file.clone()), false)
            } else if let Some(chosen) = unfinished(pair) {
                // As above, by a run that did not finish. The file it chose
                // is checked at the target unless another client sends it.
                let file = given.clone().or(chosen);
                let own = given.is_none() && file.as_ref().is_some_and(|file| !others.send(file));
                change(file, own)
            } else {
                // Only the string is compared: its file is not opened.
                let known = pair.file.as_deref().filter(|file| others.send(file));
                Decision::Manual(format!(
                    "it was not written by the installer, so its token file was not used. If it should use this bank: {}",
                    connect_command(&ctx.url, known)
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
        Decision::Change(pair, own) => ("change", Some((pair, own))),
    };
    let mut found = discover::row(CLIENT, "registration", Some(&config), Some(SERVER), state)?;
    let Some((pair, own)) = plan else {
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
        .is_some_and(|file| rewritten_in_place(&config, file));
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
    if ctx.token_file.is_none() && !own && file.is_some() && old(FILE_KEY) != file {
        found.notes.push(
            "uses the other clients' token, so the bank sees it as the same principal".to_owned(),
        );
    }
    found.credential = (!own).then(|| file.map(Cred::File));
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
        pair,
        own,
        copy,
    });
    Ok(Some(found))
}

impl Plan {
    /// The entry's own token file and the token in it.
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

    /// Why the entry was left, with where it stays and what finishes it.
    /// `refused`: the target did not take its own token file.
    pub(super) fn left(&self, ctx: &Ctx, cause: &str, refused: bool) -> String {
        let stays = self.old.as_ref().map_or_else(
            || "still names no bank".to_owned(),
            |old| format!("still names {}", old.url),
        );
        format!(
            "Google Antigravity was not re-pointed and {stays} ({cause}). To finish it: {}",
            match &self.pair.file {
                Some(_) if refused => connect_command(&ctx.url, None),
                Some(file) => connect_command(&ctx.url, Some(file)),
                None => format!(
                    "pseudolife-mcp connect {} --client antigravity --yes",
                    ctx.url
                ),
            }
        )
    }

    /// Record, before any client is written, that the entry is to follow. An
    /// interrupted run is finished by the next one even though the others no
    /// longer say which bank they left.
    pub(super) fn intend(&self) -> Result<(), String> {
        let Some(old) = &self.old else {
            return Ok(()); // It names no bank: any run may complete it.
        };
        if intended(&self.config, old, &self.pair.url).as_ref() == Some(&self.pair.file) {
            return Ok(());
        }
        let path = intent_path(&self.config, old, &self.pair.url)
            .ok_or("its configuration has no home folder")?;
        crate::credentials::reject_ancestor_redirects(&path)
            .map_err(|_| "use an unredirected ~/.pseudolife-mcp folder")?;
        // An older intent chose another token file. Without this one the
        // entry stays where it is, and says so.
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
        std::fs::create_dir_all(path.parent().unwrap_or(&path))
            .map_err(|error| error.to_string())?;
        crate::setup::files::create_exclusive(
            &path,
            json!({"from": old.url, "to": self.pair.url, "file": self.pair.file})
                .to_string()
                .as_bytes(),
        )
        .and_then(|()| crate::setup::files::sync_parent(&path))
        .map_err(|error| error.to_string())
    }

    /// The intent is kept after a change of address, so that a late save by
    /// Antigravity, which brings the old pair back, is healed by a rerun. At
    /// the same address it would undo a later choice of token file.
    fn done(&self) {
        if let Some(old) = self.old.as_ref().filter(|old| old.url == self.pair.url)
            && let Some(path) = intent_path(&self.config, old, &self.pair.url)
        {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Write the pair. `verified` is the token the target accepted, for an
    /// entry that names a token file. Returns the backup.
    pub(super) fn apply(&self, verified: Option<&str>) -> Result<PathBuf, String> {
        self.apply_with(verified, || {})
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
        let mut copy = None;
        let mut pair = self.pair.clone();
        if self.copy {
            let token = verified.ok_or("its token was not checked")?;
            let path = local_token_base(&self.config)?
                .with_extension(format!("{}.token", uuid::Uuid::new_v4()));
            let mut edit =
                crate::setup::files::PrivateEdit::prepare(&path, token.as_bytes().to_vec())
                    .map_err(|error| error.to_string())?;
            edit.commit_missing().map_err(|error| error.to_string())?;
            pair.file = Some(path);
            copy = Some(edit);
        }
        let result = self.publish(&pair, verified, &mut before_write);
        // A copy no configuration names is removed again. After anything but
        // a clean refusal one may, so it stays.
        if result.is_err()
            && let Some(mut edit) = copy
            && check_antigravity_recovery(&self.config).is_ok()
            && read(&self.config).is_ok_and(|(_, data)| entry_of(&data) == self.entry)
        {
            let _ = edit.rollback();
        }
        result
    }

    fn publish(
        &self,
        pair: &Pair,
        verified: Option<&str>,
        before_write: &mut dyn FnMut(),
    ) -> Result<PathBuf, String> {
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
            data["mcpServers"][SERVER]["env"] = settings(pair);
            let after = serde_json::to_vec_pretty(&data).map_err(|error| error.to_string())?;
            record(&self.config, pair)?;
            before_write();
            let cause = match retry_sharing(|| {
                check_antigravity_recovery(&self.config)?;
                write_antigravity(&self.config, &before, &after)
            }) {
                Ok(backup) => {
                    let (_, data) = read(&self.config)?;
                    let entry = entry_of(&data);
                    let stands = classify(Some(&entry), &self.config, &self.layout.launcher)
                        == Entry::Installed(pair.clone());
                    return if stands {
                        self.done();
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
                own: false,
                copy: false,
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
        let mut saves = 0;
        plan.apply_with(None, || {
            saves += 1;
            if saves == 1 {
                save(&plan.config, |data| {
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
        let error = plan
            .apply_with(None, || {
                save(&plan.config, |data| {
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
        let mut saves = 0;
        let error = plan
            .apply_with(None, || {
                saves += 1;
                let now = saves;
                save(&plan.config, |data| data["n"] = json!(now));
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
    fn addresses_compare_as_origins() {
        for (a, b, same) in [
            ("http://127.0.0.1:8765", "http://localhost:8765", true),
            ("http://127.0.0.1:8765", "http://[::1]:8765", true),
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
