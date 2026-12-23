//! Google Antigravity's entry in `~/.gemini/config/mcp_config.json`.
//!
//! The installers, `pseudolife-mcp update` and `pseudolife-mcp connect` agree
//! here on whose entry it is, on the exact settings we write, and on the proof
//! that we wrote them. Antigravity saves the same file itself, so every write
//! goes through `registrations::write_antigravity` under the client's setup
//! lock.
//!
//! The proof is a private receipt in `~/.pseudolife-mcp` for one config file,
//! daemon URL and token file. Its name is computed from those three values,
//! so an entry can never point us at a file of its own choosing. It is written
//! before the entry: an interruption can leave an unused receipt for the pair
//! we were about to write, never an entry of ours without one. A published
//! token file keeps its content (a late save by Antigravity can bring the pair
//! that names it back), so a new token always gets a new file.
use super::codex_config::retry_sharing;
use crate::runtime::registrations;
use crate::setup::files;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const SERVER: &str = registrations::SERVER;
const WRITER_KEY: &str = "PSEUDOLIFE_WRITER_ID";
const NO_SPAWN_KEY: &str = "PSEUDOLIFE_MCP_NO_SPAWN";
const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";

/// One bank: its address and the token file it accepts (`None` on a bank
/// that needs no token). The two are only ever written together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct Pair {
    pub url: String,
    pub file: Option<PathBuf>,
}

/// Whose entry it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Entry {
    Absent,
    /// Our launcher with exactly the two settings the guide used to show.
    Guide,
    /// Exactly what we write, and a receipt proves that we wrote it.
    Installed(Pair),
    /// Exactly what we write, without a receipt: typed by hand.
    Unproven(Pair),
    /// Anything else is the user's own.
    Custom,
}

/// The settings every entry of ours carries.
fn guide() -> Value {
    json!({WRITER_KEY: "antigravity", NO_SPAWN_KEY: "1"})
}

/// The exact `env` block of an entry for `pair`.
pub(in crate::cli) fn settings(pair: &Pair) -> Value {
    let mut env = guide();
    env[URL_KEY] = json!(pair.url);
    if let Some(file) = &pair.file {
        env[FILE_KEY] = json!(file.to_string_lossy());
    }
    env
}

/// The pair `env` names, when it holds our settings and nothing else.
fn exact_pair(env: &Value) -> Option<Pair> {
    let url = env.get(URL_KEY)?.as_str()?;
    if crate::daemon_url::validate(url).ok()? != url {
        return None;
    }
    let file = match env.get(FILE_KEY) {
        None => None,
        Some(value) => Some(PathBuf::from(value.as_str()?)).filter(|p| p.is_absolute()),
    };
    let pair = Pair {
        url: url.to_owned(),
        file,
    };
    (*env == settings(&pair)).then_some(pair)
}

/// `launcher` is the stable native launcher the entry must run.
pub(in crate::cli) fn classify(entry: Option<&Value>, config: &Path, launcher: &Path) -> Entry {
    let Some(entry) = entry else {
        return Entry::Absent;
    };
    let ours = entry.as_object().is_some_and(|keys| keys.len() == 3)
        && entry["args"] == json!([])
        && entry["command"]
            .as_str()
            .is_some_and(|command| registrations::antigravity_launcher(command, launcher));
    if !ours {
        return Entry::Custom;
    }
    if entry["env"] == guide() {
        return Entry::Guide;
    }
    match exact_pair(&entry["env"]) {
        None => Entry::Custom,
        Some(pair) if proven(config, &pair) => Entry::Installed(pair),
        Some(pair) => Entry::Unproven(pair),
    }
}

/// `~/.pseudolife-mcp`, from the config's own place under the home folder.
fn store(config: &Path) -> Result<PathBuf, String> {
    config
        .ancestors()
        .nth(3)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".pseudolife-mcp"))
        .ok_or_else(|| "Use Antigravity's own configuration path.".to_owned())
}

/// Where the installers keep the token files they generate for this client;
/// each generation adds its own id before the extension.
pub(in crate::cli) fn local_token_base(config: &Path) -> Result<PathBuf, String> {
    Ok(store(config)?.join("antigravity-local.token"))
}

/// One spelling for a path the installers and the updater join differently
/// (PowerShell passes `C:\\home\\.gemini/config\\mcp_config.json`).
fn spelled(path: &Path) -> Result<String, String> {
    let parts = path.components().collect::<PathBuf>();
    let text = parts
        .to_str()
        .ok_or("Antigravity's setup needs a Unicode home folder path.")?;
    Ok(if cfg!(windows) {
        text.strip_prefix(r"\\?\").unwrap_or(text).to_lowercase()
    } else {
        text.to_owned()
    })
}

/// Whether we generated this token file for Antigravity alone, so that a new
/// token of the same bank may take its place.
pub(in crate::cli) fn generated(config: &Path, file: &Path) -> bool {
    let Ok(base) = local_token_base(config) else {
        return false;
    };
    file.file_stem()
        .and_then(|stem| Path::new(stem).extension())
        .and_then(|id| id.to_str())
        .and_then(|id| id.parse::<uuid::Uuid>().ok())
        .is_some_and(|id| spelled(&base.with_extension(format!("{id}.token"))) == spelled(file))
}

/// Whether this token file belongs to another client's setup and changes with
/// it. Antigravity's entry never names one; it gets a copy.
pub(in crate::cli) fn rewritten_in_place(config: &Path, file: &Path) -> bool {
    // Codex may be set up under another home later: any home's copy counts.
    let codex = |path: &Path| {
        let mut parts = path.iter().rev();
        let mut is = |name: &str| {
            parts
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case(name))
        };
        is("token") && is("pseudolife")
    };
    codex(file)
        || std::fs::canonicalize(file).is_ok_and(|file| codex(&file))
        || same_file(
            &crate::setup::codex::token_copy_path(&registrations::codex_home()),
            file,
        )
        || local_client_file(config, file)
}

/// Whether this is another client's default token file, which can belong to a
/// bank on this machine or to the one that client is registered for.
pub(in crate::cli) fn local_client_file(config: &Path, file: &Path) -> bool {
    store(config).is_ok_and(|store| {
        ["claude-code", "claude-desktop", "gemini"]
            .iter()
            .any(|name| same_file(&store.join(format!("{name}.token")), file))
    })
}

/// Whether two paths open one file: through links, or in the spelling of a
/// volume that ignores case.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |path| {
            std::fs::metadata(path)
                .map(|info| (info.dev(), info.ino()))
                .ok()
        };
        if id(a).is_some() && id(a) == id(b) {
            return true;
        }
    }
    spelled(a) == spelled(b) || crate::runtime::same_path(a, b)
}

fn receipt(config: &Path, pair: &Pair) -> Result<(PathBuf, Vec<u8>), String> {
    let file = pair.file.as_deref().map(spelled).transpose()?;
    let body = serde_json::to_vec(&json!({
        "config": spelled(config)?, "url": pair.url, "file": file,
    }))
    .map_err(|error| error.to_string())?;
    let name = Sha256::digest(&body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok((
        store(config)?.join(format!("antigravity-entry.{name}.owner")),
        body,
    ))
}

fn proven(config: &Path, pair: &Pair) -> bool {
    receipt(config, pair).is_ok_and(|(path, body)| {
        crate::credentials::reject_ancestor_redirects(&path).is_ok()
            && crate::board::state::read(&path, 64 * 1024).is_ok_and(|held| held == body)
    })
}

/// Records that we are about to write `pair` into `config`. Safe to repeat.
pub(in crate::cli) fn record(config: &Path, pair: &Pair) -> Result<(), String> {
    if proven(config, pair) {
        return Ok(());
    }
    let (path, body) = receipt(config, pair)?;
    crate::credentials::reject_ancestor_redirects(&path)
        .map_err(|_| "Use an unredirected ~/.pseudolife-mcp folder.")?;
    std::fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(|e| e.to_string())?;
    files::create_exclusive(&path, &body)
        .and_then(|()| files::sync_parent(&path))
        .map_err(|error| error.to_string())
}

/// What the caller knows about the bank the entry should name.
pub(in crate::cli) enum Credential {
    /// The local bank's own configuration: its token for this client, or
    /// `None` when it needs none. We publish it in a file of our own.
    Bank(Option<String>),
    /// A token file the user already chose for this address.
    File(PathBuf),
    /// The local bank has tokens for its clients and none for this one: what
    /// to do, once its entry is to name this bank at all.
    Refused(String),
}

/// Scheme, host and port. `localhost` and 127.0.0.1 are one host here; ::1
/// is not, since another program can hold the same port on it.
fn origin(url: &str) -> Option<(String, String, Option<u16>)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = match parsed.host_str()?.trim_end_matches('.') {
        "localhost" => "127.0.0.1".to_owned(),
        host => host.to_owned(),
    };
    Some((
        parsed.scheme().to_owned(),
        host,
        parsed.port_or_known_default(),
    ))
}

pub(in crate::cli) fn same_bank(a: &str, b: &str) -> bool {
    origin(a).is_some_and(|a| Some(a) == origin(b))
}

/// Exactly one address. An entry that nobody asked to move is changed only
/// for this: at another spelling the same port can be another bank, such as
/// the end of a tunnel on the other address family.
pub(in crate::cli) fn same_origin(a: &str, b: &str) -> bool {
    let origin = |url: &str| reqwest::Url::parse(url).ok().map(|url| url.origin());
    origin(a).is_some_and(|a| Some(a) == origin(b))
}

/// Who asks, which decides what may change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::cli) enum Caller {
    /// The user named the bank: register, and move our own entry to it.
    Installer,
    /// An install of this machine's own bank, which was given no address:
    /// register, finish or repair, but leave an entry of another bank.
    Local,
    /// Nobody named a bank: only finish or repair an entry in place.
    Update,
}

pub(in crate::cli) struct Setup<'a> {
    pub config: &'a Path,
    pub launcher: &'a Path,
    /// Whose update lock keeps a prune away while the entry changes.
    pub layout: &'a crate::runtime::Layout,
    pub url: &'a str,
    pub credential: Credential,
    /// The name the generated token files derive from.
    pub base: PathBuf,
    pub caller: Caller,
    /// What the caller decided about. Anything else by now is left alone.
    pub seen: Option<&'a Seen>,
}

/// An entry as it was judged, with what its token file then held.
pub(in crate::cli) struct Seen {
    pub entry: Entry,
    pub token: Option<Option<String>>,
}
impl Seen {
    fn still(&self, entry: &Entry) -> bool {
        self.entry == *entry
            && match entry {
                Entry::Installed(pair) => pair.file.as_deref().map(read_token) == self.token,
                _ => true,
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Done {
    Unchanged,
    Registered,
    Repaired,
    /// Our entry left the bank at this address.
    Moved(String),
    /// Our entry names the bank at this address, and nobody asked to move it.
    Elsewhere(String),
}

/// Nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Refusal {
    /// The entry stays as it is until the user decides.
    Left(String),
    /// Something was in the way; the same command can succeed later.
    Failed(String),
}
impl Refusal {
    pub(in crate::cli) fn into_text(self) -> String {
        match self {
            Self::Left(text) | Self::Failed(text) => text,
        }
    }
}
fn failed(error: impl ToString) -> Refusal {
    Refusal::Failed(error.to_string())
}
fn left(text: impl Into<String>) -> Refusal {
    Refusal::Left(text.into())
}

const CHANGED: &str =
    "Antigravity's entry or its token changed during this update, so it was not written.";
const CUSTOM: &str = "Custom entry preserved: it has its own command, arguments or settings. Nothing to do if Antigravity reaches your bank. To use the installer's entry instead, remove pseudolife-memory from ~/.gemini/config/mcp_config.json and rerun the installer with Antigravity selected.";

/// A token file's current token, read the way the shim reads it.
pub(in crate::cli) fn read_token(path: &Path) -> Option<String> {
    crate::credentials::CredentialProvider::new(None, Some(path.to_path_buf()))
        .and_then(|provider| provider.snapshot())
        .ok()?
        .token()
        .map(str::to_owned)
}

/// The entry in `config`, for a caller that only looks.
pub(in crate::cli) fn inspect(config: &Path, launcher: &Path) -> Result<Entry, String> {
    let Some(bytes) = registrations::read_optional(config)? else {
        return Ok(Entry::Absent);
    };
    let data = registrations::json_bytes(&bytes)?;
    Ok(classify(
        data.get("mcpServers").and_then(|s| s.get(SERVER)),
        config,
        launcher,
    ))
}

/// An address as one argument of a printed command. A shell can expand the
/// brackets of `[::1]`, and `cmd` knows only double quotes, which work in all.
pub(in crate::cli) fn argument(url: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || ":/._-".contains(c);
    if url.starts_with('<') || url.chars().all(plain) {
        url.to_owned()
    } else if url.chars().all(|c| plain(c) || "[]".contains(c)) {
        format!("\"{url}\"")
    } else {
        crate::cli::update::seams::quote(url)
    }
}

/// The command that points an entry at a bank without tokens.
pub(in crate::cli) fn open_command(url: &str) -> String {
    format!(
        "pseudolife-mcp connect {} --client antigravity",
        argument(url)
    )
}

/// The command that points a hand-written entry at the bank at `url`: with
/// the token file already chosen for it, else by pairing this machine.
pub(in crate::cli) fn connect_command(url: &str, file: Option<&Path>) -> String {
    let url = argument(url);
    match file {
        Some(file) => format!(
            "pseudolife-mcp connect {url} --token-file {} --client antigravity",
            crate::cli::update::seams::quote(&file.to_string_lossy())
        ),
        None => format!(
            "pseudolife-mcp connect {url} --read-code --client antigravity (pseudolife-mcp invite <new name> on the bank's host prints the code)"
        ),
    }
}

impl Setup<'_> {
    fn connect(&self) -> String {
        connect_command(
            self.url,
            match &self.credential {
                Credential::File(file) => Some(file),
                Credential::Bank(_) | Credential::Refused(_) => None,
            },
        )
    }

    /// Whether an entry already names this bank and a usable credential. It
    /// may carry host options of its own (`disabled`), and nothing of it is
    /// opened unless we chose that file or wrote the entry.
    fn settled(&self, entry: &Value, whose: &Entry) -> bool {
        let env = &entry["env"];
        if env.get(TOKEN_KEY).is_some() || env[URL_KEY].as_str() != Some(self.url) {
            return false;
        }
        let named = env[FILE_KEY].as_str().map(Path::new);
        let owned = matches!(whose, Entry::Installed(_));
        match (&self.credential, named) {
            (Credential::Bank(None), None) => env.get(FILE_KEY).is_none(),
            (Credential::Bank(None), Some(file)) => owned && read_token(file).is_some(),
            (Credential::Bank(Some(token)), Some(file)) => {
                owned && read_token(file).as_ref() == Some(token)
            }
            (Credential::Bank(Some(_)), None)
            | (Credential::File(_), None)
            | (Credential::Refused(_), _) => false,
            (Credential::File(chosen), Some(file)) => {
                let token = read_token(chosen);
                token.is_some()
                    && (spelled(chosen) == spelled(file)
                        || (owned
                            && generated(self.config, file)
                            && rewritten_in_place(self.config, chosen)
                            && read_token(file) == token))
            }
        }
    }

    /// Finish, repair, move or register the entry, or say why not.
    pub(in crate::cli) fn apply(&self) -> Result<Done, Refusal> {
        self.apply_with(|| {})
    }

    /// `before_write` runs after the last comparison this module makes, so a
    /// test can save the file at the moment that matters.
    fn apply_with(&self, before_write: impl Fn()) -> Result<Done, Refusal> {
        let config = self.config;
        if !self.launcher.is_absolute() || !config.parent().is_some_and(Path::is_dir) {
            return Err(left(
                "Open Antigravity and install the native launcher first.",
            ));
        }
        crate::credentials::reject_ancestor_redirects(config)
            .map_err(|_| left("Use an unredirected Antigravity config directory."))?;
        let _lock = files::TransactionLock::acquire_for(config, "Antigravity").map_err(failed)?;
        registrations::check_antigravity_recovery(config).map_err(left)?;
        let before = files::read_config(config).map_err(failed)?;
        let mut data = match &before {
            Some(bytes) => registrations::json_bytes(bytes).map_err(left)?,
            None => json!({}),
        };
        let servers = data
            .as_object_mut()
            .ok_or_else(|| left("Expected a JSON object."))?
            .entry("mcpServers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| left("Expected an mcpServers object."))?;
        let whose = classify(servers.get(SERVER), config, self.launcher);
        if self.seen.is_some_and(|seen| !seen.still(&whose)) {
            return Err(failed(CHANGED));
        }
        let fresh = whose == Entry::Absent;
        if fresh && self.caller == Caller::Update {
            return Ok(Done::Unchanged);
        }
        let mut moved = None;
        if let Entry::Installed(pair) = &whose
            && !same_origin(&pair.url, self.url)
        {
            let stays = match self.caller {
                Caller::Installer => false,
                // The installer's rule for every app: `localhost` is this bank.
                Caller::Local => !same_bank(&pair.url, self.url),
                Caller::Update => true,
            };
            if stays {
                return Ok(Done::Elsewhere(pair.url.clone()));
            }
            // At another spelling of this machine's bank it is a repair.
            moved = (self.caller == Caller::Installer).then(|| pair.url.clone());
        }
        if let Credential::Refused(why) = &self.credential {
            return Err(left(why.clone()));
        }
        let entry = servers
            .entry(SERVER)
            .or_insert_with(|| json!({"command": self.launcher, "args": [], "env": guide()}));
        if self.settled(entry, &whose) {
            return Ok(Done::Unchanged);
        }
        match &whose {
            Entry::Absent | Entry::Guide | Entry::Installed(_) => {}
            Entry::Unproven(_) => {
                return Err(left(format!(
                    "Custom entry preserved: the installer did not write it. Nothing to do if Antigravity reaches your bank. To point it at this bank: {}",
                    self.connect()
                )));
            }
            Entry::Custom => return Err(left(CUSTOM)),
        }
        // The entry gets a copy of a file that a later setup rewrites.
        let copied = match &self.credential {
            Credential::File(file) if rewritten_in_place(self.config, file) => {
                let token =
                    read_token(file).ok_or_else(|| left("Supply a usable private token file."))?;
                Some(Credential::Bank(Some(token)))
            }
            _ => None,
        };
        let mut token_file = None;
        let pair = Pair {
            url: self.url.to_owned(),
            file: match copied.as_ref().unwrap_or(&self.credential) {
                Credential::Bank(None) => None,
                Credential::Refused(why) => return Err(left(why.clone())),
                Credential::Bank(Some(token)) => {
                    crate::credentials::CredentialProvider::new(Some(token.clone()), None)
                        .map_err(failed)?;
                    // Never refill or rewrite a file an earlier save may
                    // name with another address: publish a new pair.
                    let path = self
                        .base
                        .with_extension(format!("{}.token", uuid::Uuid::new_v4()));
                    token_file = Some(
                        files::PrivateEdit::prepare(&path, token.clone().into_bytes())
                            .map_err(failed)?,
                    );
                    Some(path)
                }
                Credential::File(file) => {
                    if !file.is_absolute() {
                        return Err(left("Supply the absolute path to the private token file."));
                    }
                    if read_token(file).is_none_or(|token| token.starts_with('\u{feff}')) {
                        return Err(left("Supply a usable private token file."));
                    }
                    Some(file.clone())
                }
            },
        };
        entry["env"] = settings(&pair);
        let after = serde_json::to_vec_pretty(&data).map_err(failed)?;
        // Serialize publication with discovery through the last prune decision.
        let _update = crate::runtime::UpdateLock::acquire(self.layout).map_err(failed)?;
        if files::read_config(config).map_err(failed)? != before {
            return Err(failed(
                "Antigravity saved its configuration during setup. Nothing was changed. Retry.",
            ));
        }
        if let Some(edit) = token_file.as_mut() {
            edit.commit_missing().map_err(failed)?;
        }
        let placed = std::cell::Cell::new(false);
        let written = record(config, &pair).and_then(|()| {
            before_write();
            retry_sharing(|| {
                registrations::check_antigravity_recovery(config)?;
                let old = before.as_deref().unwrap_or_default();
                // The user can put a new token in place at any time.
                let still_wanted = || match self.seen {
                    Some(seen) if !seen.still(&whose) => Err(CHANGED.to_owned()),
                    _ => Ok(()),
                };
                registrations::write_antigravity_if(config, old, &after, still_wanted, &placed)
            })
        });
        if let Err(error) = written {
            // A late failure may have published the entry. Only undo a new
            // credential if that never happened: Antigravity can have loaded
            // the entry, and can save its copy after this run.
            if let Some(edit) = token_file.as_mut()
                && edit.created()
                && !placed.get()
                && files::read_config(config).is_ok_and(|current| current == before)
            {
                edit.rollback()
                    .map_err(|undo| failed(format!("{error}. {undo}")))?;
            }
            // The writer names its recovery files once it has started. Before
            // that it refused the file itself (another owner, a hard link, a
            // redirected folder), and its text says what the user has to fix.
            return Err(if error.contains("; recovery files: ") {
                failed(error)
            } else {
                left(error)
            });
        }
        Ok(match moved {
            Some(from) => Done::Moved(from),
            None if fresh => Done::Registered,
            None => Done::Repaired,
        })
    }
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
