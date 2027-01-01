//! `pseudolife-mcp installer credentials ...`: the installers' board-token
//! plumbing (formerly `ops/client_credentials.py`), with the same
//! subcommands, arguments and JSON reports:
//!
//!   mint --env-file F                 give ops/.env a random PSEUDOLIFE_MCP_TOKEN when it has none
//!   token-file --principal P --path F write one client's owner-only token file
//!   bank-login --principal P --daemon-url U  store one app's token in the folder of that bank
//!   registration-env --config C --set K=V...  add missing keys to a Claude Code registration
//!   claude-settings-env --settings S --token-file T --daemon-url U [--replace]
//!   check-token-file --path F          the shim's own check of a token file
//!   write-token-file --path F [--daemon-url U]  create an owner-only token file from stdin
//!   names-address --daemon-url U       whether the text on stdin names that address
//!   gemini-guard [--config C] [--daemon-url U]  what Gemini CLI's own entry is: none, stdio, http or unreadable;
//!                                      its guard, its credential and whether it names the bank at U
//!   verify-token-file --daemon-url U --token-file T  verify a current install's token without writes
//!   board --daemon-url U [--token-file T]  one line: whether the board is on
//!
//! Token values arrive through PSEUDOLIFE_INSTALLER_TOKEN /
//! PSEUDOLIFE_INSTALLER_TOKENS or stdin, never the command line, and are
//! never printed. Reports are JSON on stdout (`board` prints its line);
//! exit 1 means failed.
use crate::bank_address::Address;
use crate::bank_store::{self, App, BankStore, OpenError, Reason, TokenFor};
use crate::cli::connect::files::{self, Fail, Read as JsonRead, TokenFail};
use crate::cli::connect::pyjson::{self, Dict, J};
use crate::cli::entries::folders::{HeldUp, Named, Standing};
use crate::cli::entries::json as entries;
pub(in crate::cli) use crate::cli::entries::own_bank::parse_token_map;
use crate::cli::entries::own_bank::token_for;
use crate::runtime::registrations;
use crate::setup::codex::{self, SetupError};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const SERVER: &str = "pseudolife-memory";
const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";
const TOKENS_KEY: &str = "PSEUDOLIFE_MCP_TOKENS";
const TOKEN_FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const DAEMON_URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const SOURCE_ENV: &str = "PSEUDOLIFE_INSTALLER_TOKEN";
const MAP_SOURCE_ENV: &str = "PSEUDOLIFE_INSTALLER_TOKENS";
const MINTED_COMMENT: &str = "# Bearer token minted by the installer: the agent board needs one. See 'Turning the board on' in docs/guide/configuration.md.";
pub(super) const USAGE: &str = "usage: pseudolife-mcp installer credentials mint --env-file F | token-file --principal P --path F | bank-login --principal P --daemon-url U | registration-env --config C [--set K=V]... | claude-settings-env --settings S --token-file T --daemon-url U [--replace] | check-token-file --path F | write-token-file --path F [--daemon-url U] | antigravity --config C --command P --daemon-url U (--path P | --token-file T [--keep]) | names-address --daemon-url U | gemini-guard [--config C] [--daemon-url U] | verify-token-file --daemon-url U --token-file T | board --daemon-url U [--token-file T]";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Parsed `--name value` options (repeatable `--set`, flag `--replace`).
#[derive(Default, Debug)]
struct Options {
    values: Vec<(String, String)>,
    sets: Vec<String>,
    replace: bool,
    keep: bool,
}
impl Options {
    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name)
            .ok_or_else(|| format!("--{name} is required"))
    }
}

fn parse(args: &[String], allowed: &[&str]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut items = args.iter();
    while let Some(item) = items.next() {
        let Some(name) = item.strip_prefix("--") else {
            return Err(format!("unexpected argument {item:?}"));
        };
        let (name, inline) = match name.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (name, None),
        };
        if !allowed.contains(&name) {
            return Err(format!("unknown option --{name}"));
        }
        if name == "replace" || name == "keep" {
            options.replace |= name == "replace";
            options.keep |= name == "keep";
            continue;
        }
        let value = match inline {
            Some(v) => v,
            None => items
                .next()
                .cloned()
                .ok_or_else(|| format!("--{name} needs a value"))?,
        };
        if name == "set" {
            options.sets.push(value);
        } else if options.get(name).is_some() {
            return Err(format!("--{name} given twice"));
        } else {
            options.values.push((name.to_owned(), value));
        }
    }
    Ok(options)
}

fn emit(report: &Value) -> u8 {
    let failed = report["status"] == "failed";
    let mut stdout = io::stdout().lock();
    // json.dumps(report): the installers read `"key": "value"` spacing.
    if writeln!(stdout, "{}", super::state::py_dumps(report)).is_err() {
        return 1;
    }
    u8::from(failed)
}

fn failed(recovery: impl Into<String>) -> Value {
    json!({"status": "failed", "recovery": recovery.into()})
}

fn fail_value(error: Fail) -> Value {
    failed(format!(
        "{} while writing; check the target's permissions, then re-run",
        error.0
    ))
}

/// Arguments follow `installer credentials`.
pub(super) fn run(args: &[String]) -> u8 {
    let Some((command, rest)) = args.split_first() else {
        return usage("expected a credentials step");
    };
    let allowed: &[&str] = match command.as_str() {
        "mint" => &["env-file"],
        "token-file" => &["principal", "path"],
        "bank-login" => &["principal", "daemon-url"],
        "registration-env" => &["config", "set"],
        "claude-settings-env" => &["settings", "token-file", "daemon-url", "replace"],
        "check-token-file" => &["path"],
        "write-token-file" => &["path", "daemon-url"],
        "antigravity" => &[
            "config",
            "command",
            "daemon-url",
            "token-file",
            "path",
            "keep",
        ],
        "names-address" => &["daemon-url"],
        "gemini-guard" => &["config", "daemon-url"],
        "board" | "verify-token-file" => &["daemon-url", "token-file"],
        "--help" | "-h" => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return 0;
        }
        _ => return usage(&format!("unknown credentials step {command:?}")),
    };
    let options = match parse(rest, allowed) {
        Ok(options) => options,
        Err(message) => return usage(&message),
    };
    let report = (|| -> Result<Value, String> {
        Ok(match command.as_str() {
            "mint" => mint(Path::new(options.need("env-file")?)),
            "token-file" => {
                token_file(options.need("principal")?, Path::new(options.need("path")?))
            }
            "bank-login" => bank_login(options.need("principal")?, options.need("daemon-url")?),
            "registration-env" => {
                registration_env(Path::new(options.need("config")?), &options.sets)?
            }
            "claude-settings-env" => claude_settings_env(
                Path::new(options.need("settings")?),
                options.need("token-file")?,
                options.need("daemon-url")?,
                options.replace,
                &crate::cli::update::settings_held_up,
            ),
            "check-token-file" => check_token_file(Path::new(options.need("path")?)),
            "write-token-file" => {
                write_token_file(Path::new(options.need("path")?), options.get("daemon-url"))
            }
            "antigravity" => {
                antigravity(&options).unwrap_or_else(|why| failed(antigravity_recovery(why)))
            }
            "names-address" => {
                let mut text = Vec::new();
                let _ = io::stdin().lock().take(1024 * 1024).read_to_end(&mut text);
                let named =
                    names_address(&String::from_utf8_lossy(&text), options.need("daemon-url")?);
                json!({"status": if named {"named"} else {"other"}})
            }
            "gemini-guard" => gemini_guard(
                &options
                    .get("config")
                    .map_or_else(registrations::gemini_settings, PathBuf::from),
                options.get("daemon-url"),
            ),
            "verify-token-file" => {
                let url = options.need("daemon-url")?;
                let path = Path::new(options.need("token-file")?);
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(verify_token(
                        url,
                        path,
                        |url| bank_store::open(url, path),
                        codex::verify_installer_credential,
                    )),
                    Err(_) => failed("The credential check could not start. Rerun the installer."),
                }
            }
            _ => {
                let line = board(options.need("daemon-url")?, options.get("token-file"));
                let _ = writeln!(io::stdout().lock(), "{line}");
                return Ok(Value::Null);
            }
        })
    })();
    match report {
        Ok(Value::Null) => 0,
        Ok(report) => emit(&report),
        Err(message) => usage(&message),
    }
}

fn usage(message: &str) -> u8 {
    let _ = writeln!(
        io::stderr().lock(),
        "installer credentials: {message}\n{USAGE}"
    );
    2
}

// -- mint ---------------------------------------------------------------------

/// The last `KEY=value` line's value, stripped (`_active_value`).
fn active_value(text: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    text.split('\n')
        .filter_map(|line| line.strip_prefix(prefix.as_str()))
        .map(|value| value.strip_suffix('\r').unwrap_or(value).trim().to_owned())
        .next_back()
        .unwrap_or_default()
}

fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "no secure random source is available".to_owned())?;
    Ok(base64url(&bytes))
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn mint(env_file: &Path) -> Value {
    // Compose takes a shell value over ops/.env, so a token in the
    // installer's environment already is the daemon's token.
    if env(TOKEN_KEY).is_some() || env(TOKENS_KEY).is_some() {
        return json!({"status": "present"});
    }
    let text = match std::fs::read(env_file) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return failed("ops/.env is not UTF-8 text; save it as UTF-8, then re-run"),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return fail_value(Fail(files::os_error_name(&error))),
    };
    if !active_value(&text, TOKEN_KEY).is_empty() || !active_value(&text, TOKENS_KEY).is_empty() {
        return json!({"status": "present"});
    }
    let token = match new_token() {
        Ok(token) => token,
        Err(message) => return failed(message),
    };
    // An empty `PSEUDOLIFE_MCP_TOKEN=` line takes the token in place.
    let mut replaced = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let body = line.strip_suffix('\r');
        let cr = if body.is_some() { "\r" } else { "" };
        let body = body.unwrap_or(line);
        if !replaced
            && body
                .strip_prefix(&format!("{TOKEN_KEY}="))
                .is_some_and(|rest| rest.chars().all(|c| c == ' ' || c == '\t'))
        {
            lines.push(format!("{TOKEN_KEY}={token}{cr}"));
            replaced = true;
        } else {
            lines.push(line.to_owned());
        }
    }
    let mut text = if replaced { lines.join("\n") } else { text };
    if !replaced {
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str(eol);
        }
        text.push_str(&format!("{MINTED_COMMENT}{eol}{TOKEN_KEY}={token}{eol}"));
    }
    match files::write_private(env_file, text.as_bytes()) {
        Ok(()) => json!({"status": "minted"}),
        Err(error) => fail_value(error),
    }
}

// -- token-file ---------------------------------------------------------------

/// This client's own entry in the token map, else the singular token.
fn principal_token(principal: &str) -> Result<Option<String>, String> {
    token_for(principal, env(MAP_SOURCE_ENV), env(SOURCE_ENV))
}

/// The installer brought a token map that has none for `principal`, and no
/// single token: the bank asks for a token that this app does not have.
pub(super) fn map_without(principal: &str) -> bool {
    env(MAP_SOURCE_ENV).is_some_and(|map| !map.trim().is_empty())
        && matches!(principal_token(principal), Ok(None))
}

fn read_token(path: &Path) -> Result<Option<String>, &'static str> {
    crate::credentials::CredentialProvider::new(None, Some(path.to_path_buf()))
        .and_then(|provider| provider.snapshot())
        .map(|snapshot| snapshot.token().map(str::to_owned))
        .map_err(|error| error.0)
}

fn token_file(principal: &str, path: &Path) -> Value {
    let source = match principal_token(principal) {
        Ok(source) => source,
        Err(message) => return failed(message),
    };
    let exists = std::fs::symlink_metadata(path).is_ok();
    let Some(source) = source else {
        if !exists {
            return json!({"status": "tokenless"});
        }
        return match read_token(path) {
            Ok(_) => json!({"status": "ready", "path": path}),
            Err(reason) => failed(format!(
                "the existing token file {} cannot be used ({reason}); fix it, or re-run with the token in the environment so it is rewritten",
                path.display()
            )),
        };
    };
    if exists && read_token(path).ok().flatten().as_deref() == Some(source.as_str()) {
        return json!({"status": "ready", "path": path});
    }
    // As credentials._write_token_file: the token is validated before
    // anything is written, and the private edit refuses a link or a
    // redirected ancestor instead of writing through it.
    let written = crate::credentials::CredentialProvider::new(Some(source.clone()), None)
        .map_err(|error| error.to_string())
        .and_then(|_| {
            crate::setup::files::PrivateEdit::prepare(path, source.as_bytes().to_vec())
                .and_then(|mut edit| edit.commit())
                .map_err(|error| error.to_string())
        });
    if let Err(cause) = written {
        return failed(format!(
            "could not write the token file {}: {cause}",
            path.display()
        ));
    }
    match read_token(path) {
        Ok(Some(token)) if token == source => json!({"status": "ready", "path": path}),
        _ => failed(format!(
            "could not write the token file {}: credential file validation failed",
            path.display()
        )),
    }
}

/// The login one app has at the bank this run sets up, in the folder of
/// `url`: `path` names the file. [`keep_own`] says what becomes of one that is
/// there already. A file for another address is never touched.
fn bank_login(principal: &str, url: &str) -> Value {
    match own_login(principal, url) {
        Ok(Some((path, _))) => json!({"status": "ready", "path": path}),
        Ok(None) => json!({"status": "tokenless"}),
        Err(why) => failed(why),
    }
}

/// [`bank_login`]'s file and token; `None` when the bank has no token.
pub(super) fn own_login(principal: &str, url: &str) -> Result<Option<(PathBuf, String)>, String> {
    use crate::cli::entries::folders::app_name;
    const APPS: [App; 5] = [
        App::Antigravity,
        App::ClaudeCode,
        App::ClaudeDesktop,
        App::Codex,
        App::Gemini,
    ];
    let Some(app) = APPS.into_iter().find(|app| app_name(*app) == principal) else {
        return Err(format!("no app is called {principal:?}"));
    };
    Address::parse(url).map_err(
        |_| "the daemon URL is not an http(s) address; give one such as http://127.0.0.1:8765",
    )?;
    let Some(token) = principal_token(principal)? else {
        return Ok(None);
    };
    crate::cli::update::own_address(url, Some(app))?;
    keep_own(app, url, &token).map(Some)
}

/// Store this computer's own token for `app`, or keep the login the app has
/// at `url` already: it can be one of its own, from a pairing or the token
/// map, and open sessions read that file. Only one the bank refuses is
/// replaced. One that no entry of the app names stays too, but not as this
/// app's when another app uses it or its name is no app's: this app then gets
/// the token in another file. The caller has asked
/// [`crate::cli::update::own_address`]. The file, and its token.
pub(super) fn keep_own(app: App, url: &str, token: &str) -> Result<(PathBuf, String), String> {
    let address =
        Address::parse(url).map_err(|_| crate::daemon_url::INVALID_URL_MESSAGE.to_owned())?;
    let store = BankStore::for_user().map_err(|error| error.to_string())?;
    let mut reason = Reason::OwnBank;
    let present = store
        .find(&address, app)
        .map_err(|error| error.to_string())?;
    if let Some(present) = present
        && let Some(pair) = bank_store::open(url, &present).ok().flatten()
        && pair.token() != token
    {
        match crate::cli::update::standing(app, &present, &pair) {
            Standing::Keep => return Ok((present, pair.token().to_owned())),
            Standing::Replace => {}
            Standing::Beside => reason = Reason::SamePair,
        }
    }
    let path = store
        .put(&address, app, token, reason)
        .map_err(|error| error.to_string())?;
    Ok((path, token.to_owned()))
}

/// Whether an entry's address, if it has one, is `url`.
fn same_address(held: Option<&J>, url: &str) -> bool {
    match held.filter(|held| held.truthy()) {
        None => true,
        Some(held) => held
            .as_str()
            .and_then(|held| Address::parse(held).ok())
            .is_some_and(|held| Address::parse(url).as_ref() == Ok(&held)),
    }
}

// -- registration-env / claude-settings-env -----------------------------------

fn load(path: &Path) -> Result<Dict, Value> {
    match files::load_json(path) {
        Ok(JsonRead::Ok(data)) => Ok(data),
        Ok(JsonRead::Missing) => Ok(Vec::new()),
        Ok(JsonRead::Error(message)) => Err(failed(message)),
        Err(_) => Err(failed(format!(
            "{} cannot be read; fix it, then re-run",
            path.display()
        ))),
    }
}

fn pairs(values: &[String]) -> Result<Vec<(String, String)>, String> {
    values
        .iter()
        .map(|item| match item.split_once('=') {
            Some((key, value)) if !key.is_empty() => Ok((key.to_owned(), value.to_owned())),
            _ => Err("--set takes KEY=VALUE".to_owned()),
        })
        .collect()
}

fn registration_env(config: &Path, sets: &[String]) -> Result<Value, String> {
    let wanted = pairs(sets)?;
    let mut data = match load(config) {
        Ok(data) => data,
        Err(report) => return Ok(report),
    };
    let place = entries::claude_registration_in(config.to_path_buf());
    let Some(J::Dict(entry)) = place.within(&data) else {
        return Ok(json!({"status": "absent", "backup": null}));
    };
    // entry.get("type", "stdio") == "stdio": a key that is there but null
    // is not stdio.
    let stdio = !pyjson::has(entry, "type")
        || pyjson::get(entry, "type").is_some_and(|t| t.as_str() == Some("stdio"));
    if !stdio || !pyjson::get(entry, "command").is_some_and(J::truthy) {
        return Ok(json!({"status": "unsupported", "backup": null}));
    }
    let mut env_block: Dict = match pyjson::get(entry, "env") {
        None => Vec::new(),
        Some(J::Dict(env)) => env.clone(),
        Some(other) if !other.truthy() => Vec::new(),
        Some(_) => return Ok(json!({"status": "unsupported", "backup": null})),
    };
    let has_credential = pyjson::get(&env_block, TOKEN_KEY).is_some_and(J::truthy)
        || pyjson::get(&env_block, TOKEN_FILE_KEY).is_some_and(J::truthy);
    // Address and token file belong together: an entry of another bank gets
    // neither, and a credential the entry has already gets no address here
    // (`entries::folders` tells which bank it means).
    let another_bank = wanted.iter().any(|(key, url)| {
        key == DAEMON_URL_KEY && !same_address(pyjson::get(&env_block, DAEMON_URL_KEY), url)
    });
    let additions: Vec<(String, String)> = wanted
        .into_iter()
        .filter(|(key, _)| {
            let half = key == TOKEN_FILE_KEY || key == DAEMON_URL_KEY;
            !(pyjson::has(&env_block, key) || (half && (has_credential || another_bank)))
        })
        .collect();
    if additions.is_empty() {
        return Ok(json!({"status": "unchanged", "backup": null}));
    }
    for (key, value) in additions {
        env_block.push((key, J::Str(value)));
    }
    let way = place.env_way();
    let mut backup = None;
    if let Err(error) = entries::save_env(config, &mut data, &way, env_block, true, &mut backup) {
        return Ok(fail_value(error));
    }
    Ok(json!({"status": "updated", "backup": backup}))
}

/// What the installers print when Claude Code's settings stay as they are for
/// the sake of another entry.
fn held_settings(held: HeldUp) -> Value {
    let (why, way_out) = match held {
        HeldUp::By { who, way_out } => (format!("{who} takes a part of its login there"), way_out),
        HeldUp::Unread(why) => (why, "Solve that".into()),
    };
    json!({"status": "held", "backup": null, "recovery": format!(
        "Claude Code's hooks did not get their login, because it would go into its settings, and {why}. {way_out}. Then run the installer again"
    )})
}

/// `held_up` tells who else works with the login in the settings
/// ([`crate::cli::update::settings_held_up`]).
fn claude_settings_env(
    settings: &Path,
    token_path: &str,
    daemon_url: &str,
    replace: bool,
    held_up: &dyn Fn(&Named, &Named) -> Option<HeldUp>,
) -> Value {
    if !replace && (env(TOKEN_KEY).is_some() || env(TOKEN_FILE_KEY).is_some()) {
        return json!({"status": "kept", "backup": null});
    }
    let mut data = match load(settings) {
        Ok(data) => data,
        Err(report) => return report,
    };
    let mut env_block: Dict = match pyjson::get(&data, "env") {
        None => Vec::new(),
        Some(J::Dict(env)) => env.clone(),
        Some(other) if !other.truthy() => Vec::new(),
        Some(_) => return failed("settings.json 'env' is not an object; fix it, then re-run"),
    };
    let existed = std::fs::symlink_metadata(settings).is_ok();
    let way = entries::claude_settings_in(settings.to_path_buf()).env_way();
    let mut saved = None;
    let named = |env: &Dict| {
        [DAEMON_URL_KEY, TOKEN_FILE_KEY, TOKEN_KEY].map(|key| {
            pyjson::get(env, key).map(|value| value.as_str().unwrap_or_default().to_owned())
        })
    };
    let before = named(&env_block);
    if replace {
        let wanted = [(TOKEN_FILE_KEY, token_path), (DAEMON_URL_KEY, daemon_url)];
        let mut changed: Vec<&str> = wanted
            .iter()
            .filter(|(key, value)| pyjson::get(&env_block, key).and_then(J::as_str) != Some(value))
            .map(|(key, _)| *key)
            .collect();
        changed.sort_unstable();
        if changed.is_empty() {
            return json!({"status": "unchanged", "backup": null, "changed": []});
        }
        for (key, value) in wanted {
            pyjson::set(&mut env_block, key, J::Str(value.to_owned()));
        }
        if let Some(held) = held_up(&before, &named(&env_block)) {
            return held_settings(held);
        }
        if let Err(error) =
            entries::save_env(settings, &mut data, &way, env_block, existed, &mut saved)
        {
            return fail_value(error);
        }
        return json!({"status": "updated", "backup": saved, "changed": changed});
    }
    if pyjson::get(&env_block, TOKEN_KEY).is_some_and(J::truthy)
        || pyjson::get(&env_block, TOKEN_FILE_KEY).is_some_and(J::truthy)
        || !same_address(pyjson::get(&env_block, DAEMON_URL_KEY), daemon_url)
    {
        return json!({"status": "kept", "backup": null});
    }
    let url_set = pyjson::get(&env_block, DAEMON_URL_KEY).is_some_and(J::truthy);
    pyjson::set(
        &mut env_block,
        TOKEN_FILE_KEY,
        J::Str(token_path.to_owned()),
    );
    if !url_set {
        pyjson::set(
            &mut env_block,
            DAEMON_URL_KEY,
            J::Str(daemon_url.to_owned()),
        );
    }
    if let Some(held) = held_up(&before, &named(&env_block)) {
        return held_settings(held);
    }
    if let Err(error) = entries::save_env(settings, &mut data, &way, env_block, existed, &mut saved)
    {
        return fail_value(error);
    }
    json!({"status": "updated", "backup": saved})
}

/// Whether `text`, a registration as an app prints it, names the bank at
/// `url`: a whole address is compared, never a piece of text.
fn names_address(text: &str, url: &str) -> bool {
    let Ok(wanted) = Address::parse(url) else {
        return false;
    };
    text.split(|c: char| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | ','))
        .filter_map(|word| {
            let (scheme, rest) = word.split_once("://")?;
            let host = rest.split(['/', '?', '#']).next()?;
            Address::parse(&format!("{scheme}://{host}")).ok()
        })
        .any(|named| named == wanted)
}

// -- check-token-file / write-token-file --------------------------------------

fn check_token_file(path: &Path) -> Value {
    match read_token(path) {
        Ok(Some(token)) if token.starts_with('\u{feff}') => failed(
            "the file starts with a UTF-8 byte-order mark, which the shim would send as part of the token; write it without one",
        ),
        Ok(Some(_)) => json!({"status": "ready"}),
        Ok(None) => failed("the token file holds no token"),
        Err(reason) => failed(reason),
    }
}

fn write_token_file(path: &Path, url: Option<&str>) -> Value {
    let target: PathBuf =
        crate::credentials::absolute_expanded(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(why) = url.and_then(|url| crate::bank_login::other_folder(&target, url)) {
        return failed(why);
    }
    let mut data = Vec::new();
    let _ = io::stdin().lock().take(64 * 1024).read_to_end(&mut data);
    match files::write_token_file(&target, &data) {
        Ok(()) => json!({"status": "written", "path": target}),
        Err(TokenFail::Helper(message)) => failed(message),
        Err(TokenFail::Name(name)) => failed(format!(
            "{name} while writing; check the target's permissions, then re-run"
        )),
    }
}

// The config can name a generation, but cannot choose where we read or
// write. Only a private receipt for this config and bank proves ownership.
fn local_generation(base: &Path, id: uuid::Uuid) -> PathBuf {
    base.with_extension(format!("{id}.token"))
}

fn local_receipt(config: &Path, url: &str, path: &Path) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&json!({"config":config, "url":url, "file":path})).map_err(|e| e.to_string())
}

fn managed_local(base: &Path, value: &Value, config: &Path, url: &str) -> Option<PathBuf> {
    let named = Path::new(value.as_str()?);
    let id = named
        .file_stem()?
        .to_str()?
        .rsplit_once('.')?
        .1
        .parse()
        .ok()?;
    let path = local_generation(base, id);
    if path != named || !path.is_absolute() {
        return None;
    }
    let receipt = crate::board::state::read(&path.with_extension("owner"), 64 * 1024).ok()?;
    (receipt == local_receipt(config, url, &path).ok()?).then_some(path)
}

/// Antigravity's entry is not ours to change, and may well work as it is.
const CUSTOM_ENTRY: &str = "Custom entry preserved. Nothing to do if Antigravity reaches your bank. Otherwise remove the pseudolife-memory entry from ~/.gemini/config/mcp_config.json and run the installer again";

/// The entry names another address than this run's. That can be another name
/// of the same bank, which nothing here can tell.
const OTHER_BANK: &str = "Custom entry preserved. It names another address, which may be another bank. For Antigravity to use this one, remove the pseudolife-memory entry from ~/.gemini/config/mcp_config.json and run the installer again";

/// What the installers print when the step stops.
fn antigravity_recovery(why: String) -> String {
    if why.starts_with(CUSTOM_ENTRY) || why.starts_with(OTHER_BANK) {
        return why;
    }
    format!(
        "{}. Check ~/.gemini/config/mcp_config.json, then rerun.",
        why.trim_end_matches('.')
    )
}

fn antigravity(options: &Options) -> Result<Value, String> {
    let config = Path::new(options.need("config")?);
    let launcher = options.need("command")?;
    let url = crate::daemon_url::validate(options.need("daemon-url")?)?;
    if !Path::new(launcher).is_absolute() || !config.parent().is_some_and(Path::is_dir) {
        return Err("Open Antigravity and install the native launcher first.".into());
    }
    crate::credentials::reject_ancestor_redirects(config)
        .map_err(|_| "Use an unredirected Antigravity config directory.")?;
    let _lock = crate::setup::files::TransactionLock::acquire_for(config, "Antigravity")
        .map_err(|e| e.to_string())?;
    registrations::clear_finished_antigravity(config)?;
    registrations::check_antigravity_recovery(config)?;
    let before = crate::setup::files::read_config(config).map_err(|e| e.to_string())?;
    let mut data = match &before {
        Some(bytes) => registrations::antigravity_json(config, bytes)?,
        None => json!({}),
    };
    let servers = data
        .as_object_mut()
        .ok_or("Expected a JSON object.")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Expected an mcpServers object.")?;
    let fresh = !servers.contains_key(SERVER);
    let guide = json!({
        "PSEUDOLIFE_WRITER_ID": "antigravity",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1"
    });
    let entry = servers
        .entry(SERVER)
        .or_insert_with(|| json!({"command": launcher, "args": [], "env": guide}));
    let supplied = options.get("token-file");
    let elsewhere = entry["env"][DAEMON_URL_KEY]
        .as_str()
        .and_then(|named| Address::parse(named).ok())
        .is_some_and(|named| Address::parse(&url).is_ok_and(|wanted| named != wanted));
    let kept = if elsewhere { OTHER_BANK } else { CUSTOM_ENTRY };
    let custom = &match supplied {
        // A pairing code is spent by now, and this file exists.
        Some(file) if !file.is_empty() => format!(
            "{kept}, with --token-file {} (PowerShell: -TokenFile) in place of a pairing code or --read-token.",
            crate::cli::update::seams::quote(file)
        ),
        _ => format!("{kept}."),
    };
    let custom = custom.as_str();
    let command = entry["command"].as_str().ok_or(custom)?;
    let settings = entry["env"].as_object().ok_or(custom)?;
    let local = if supplied.is_none() {
        principal_token("antigravity")?
    } else {
        None
    };
    let mut expected_file = match supplied {
        Some("") => None,
        Some(file) => Some(file),
        None if local.is_some() => Some(options.need("path")?),
        None if env(MAP_SOURCE_ENV).is_some_and(|s| !s.trim().is_empty()) => {
            return Err("Configure a token for the antigravity principal.".into());
        }
        None => None,
    };
    // Only read the installer's selected file. Never follow a path taken
    // from a custom registration or send its credential to a new origin.
    let configured = settings.contains_key(DAEMON_URL_KEY)
        || settings.contains_key(TOKEN_FILE_KEY)
        || settings.contains_key(TOKEN_KEY);
    if configured && options.keep {
        // It names its bank already. Whether its login works, and where it
        // lies, is looked at for every app alike at the end of the run.
        return Ok(json!({"status":"unchanged"}));
    }
    let owned;
    if configured && local.is_some() {
        owned = managed_local(
            Path::new(options.need("path")?),
            settings.get(TOKEN_FILE_KEY).ok_or(custom)?,
            config,
            &url,
        )
        .ok_or(custom)?;
        expected_file = Some(owned.to_str().ok_or(custom)?);
    }
    let mut expected = guide.clone();
    expected[DAEMON_URL_KEY] = json!(url);
    if let Some(file) = expected_file {
        expected[TOKEN_FILE_KEY] = json!(file);
    }
    if configured {
        // A missing URL inherits the host environment, even on loopback.
        if settings.get(DAEMON_URL_KEY) != expected.get(DAEMON_URL_KEY)
            || settings.get(TOKEN_FILE_KEY) != expected.get(TOKEN_FILE_KEY)
            || settings.contains_key(TOKEN_KEY)
        {
            return Err(custom.into());
        }
        if expected_file.is_none_or(|file| {
            let path = Path::new(file);
            path.is_absolute()
                && read_token(path).is_ok_and(|v| v.is_some() && (local.is_none() || v == local))
        }) {
            return Ok(json!({"status":"unchanged"}));
        }
        // Only the exact managed entry can authorise re-creating a lost
        // local file. Client-only paths belong to the operator.
        if local.is_none()
            || entry["env"] != expected
            || !std::fs::symlink_metadata(expected_file.ok_or(custom)?)
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Err(custom.into());
        }
    }
    // Never attach the installer's credential to a different program or
    // combine it with even a partial connection supplied by the host.
    if entry["args"] != json!([])
        || entry.as_object().is_none_or(|o| o.len() != 3)
        || (!configured && entry["env"] != guide)
    {
        return Err(custom.into());
    }
    if !registrations::antigravity_launcher(command, Path::new(launcher)) {
        return Err("The configured command does not resolve to the installed launcher. Set command to the launcher's full path.".into());
    }
    entry["env"] = expected;
    let mut edit = None;
    if let Some(file) = expected_file {
        let path = Path::new(file);
        if !path.is_absolute() {
            return Err("Supply the absolute path to the private token file.".into());
        }
        if let Some(source) = local {
            crate::credentials::CredentialProvider::new(Some(source.clone()), None)
                .map_err(|e| e.to_string())?;
            // A stale save may still name the missing file at another URL.
            // Never refill it, even temporarily. Publish the new pair together.
            let new_path = local_generation(Path::new(options.need("path")?), uuid::Uuid::new_v4());
            entry["env"][TOKEN_FILE_KEY] = json!(new_path);
            edit = Some(
                crate::setup::files::PrivateEdit::prepare(&new_path, source.into_bytes())
                    .map_err(|e| e.to_string())?,
            );
        } else if check_token_file(path)["status"] != "ready" {
            return Err("Supply a usable private token file.".into());
        }
    }
    let after = serde_json::to_vec_pretty(&data).map_err(|e| e.to_string())?;
    // Serialize publication with discovery through the last prune decision.
    let _update = crate::runtime::UpdateLock::acquire(&crate::runtime::default_layout()?)?;
    if let Some(edit) = edit.as_mut() {
        if crate::setup::files::read_config(config).map_err(|e| e.to_string())? != before {
            return Err(
                "Antigravity saved its configuration during setup. Nothing was changed.".into(),
            );
        }
        edit.commit_missing().map_err(|e| e.to_string())?;
        let receipt = edit.path().with_extension("owner");
        crate::setup::files::create_exclusive(&receipt, &local_receipt(config, &url, edit.path())?)
            .and_then(|()| crate::setup::files::sync_parent(&receipt))
            .map_err(|e| e.to_string())?;
    }
    if let Err(error) = entries::exchange(
        App::Antigravity,
        config,
        before.as_deref().unwrap_or_default(),
        &after,
    )
    .map_err(|stopped| stopped.why)
    {
        // A late failure may have published the registration. Only undo a
        // new credential if the original config is still in place.
        if let Some(edit) = edit.as_mut()
            && edit.created()
            && crate::setup::files::read_config(config).is_ok_and(|current| current == before)
        {
            edit.rollback().map_err(|e| format!("{error}. {e}"))?;
        }
        return Err(error);
    }
    Ok(json!({"status":if fresh {"registered"} else {"repaired"}}))
}

/// Gemini CLI's own `pseudolife-memory` entry in the settings at `path`, or
/// why it cannot be read. `Ok(None)` only for a file that certainly has none:
/// the installers then add one, which replaces whatever is there.
fn gemini_entry(path: &Path) -> Result<Option<serde_json::Map<String, Value>>, String> {
    let Some(bytes) = registrations::read_optional(path)? else {
        return Ok(None);
    };
    let config = registrations::gemini_json(&bytes)?;
    let config = config.as_object().ok_or("not a JSON object")?;
    let servers = match config.get("mcpServers") {
        None | Some(Value::Null) => return Ok(None),
        Some(servers) => servers
            .as_object()
            .ok_or("its mcpServers is not an object")?,
    };
    let Some(entry) = servers.get(SERVER) else {
        return Ok(None);
    };
    entry
        .as_object()
        .cloned()
        .map(Some)
        .ok_or_else(|| format!("its {SERVER} entry is not an object"))
}

/// What the installers know about Gemini CLI's entry. `entry` is `none` (the
/// app has no entry of this name), `stdio` (with its `command`), `http` or
/// `unreadable` (with the `recovery` to print); `bank` is `this` when the
/// entry names `url`, `other` when it names another address and `unnamed`
/// when it names none. `status` and `credential` tell about the no-spawn
/// guard and the login of a stdio entry. The file is only read.
fn gemini_guard(path: &Path, url: Option<&str>) -> Value {
    let unreadable = |why: &str| {
        json!({"status": "not-verified", "entry": "unreadable", "recovery": format!(
            "Gemini CLI's settings file {} could not be used ({why}), so it was left as it is. Correct it, then rerun the installer.",
            path.display()
        )})
    };
    let entry = match gemini_entry(path) {
        Ok(Some(entry)) => entry,
        Ok(None) => return json!({"status": "not-verified", "entry": "none"}),
        Err(why) => return unreadable(&why),
    };
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let bank = |named: Option<&str>| match (named, url) {
        (None, _) => "unnamed",
        (Some(named), Some(url)) if names_address(named, url) => "this",
        _ => "other",
    };
    // Gemini CLI's own order: httpUrl, then url, then command.
    if let Some(address) = text("httpUrl").or_else(|| text("url")) {
        return json!({"status": "not-verified", "entry": "http", "bank": bank(Some(address))});
    }
    let Some(command) = text("command") else {
        return unreadable(&format!(
            "its {SERVER} entry has neither a command nor an address"
        ));
    };
    let env = match entry.get("env") {
        None => Some(serde_json::Map::new()),
        Some(env) => env.as_object().cloned(),
    };
    let set = |key: &str| env.as_ref().and_then(|env| env.get(key));
    let filled = |key: &str| {
        set(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let mut report = json!({"status": "not-verified", "entry": "stdio", "command": command,
        "bank": bank(filled(DAEMON_URL_KEY))});
    let guard = set(codex::NO_SPAWN_KEY);
    if env.is_some() && guard.is_none_or(Value::is_string) {
        let guarded = crate::lifecycle::spawn_disabled(guard.and_then(Value::as_str));
        let credential = filled(TOKEN_KEY).or_else(|| filled(TOKEN_FILE_KEY));
        report["status"] = json!(if guarded { "enabled" } else { "absent" });
        report["credential"] = json!(if credential.is_some() {
            "configured"
        } else {
            "missing"
        });
    }
    report
}

async fn verify_token(
    url: &str,
    token_file: &Path,
    read: impl FnOnce(&str) -> Result<Option<TokenFor>, OpenError>,
    probe: impl AsyncFnOnce(&TokenFor) -> Result<(), SetupError>,
) -> Value {
    let Ok(url) = crate::daemon_url::validate(url) else {
        return failed(
            "The installer daemon URL is invalid. Supply an HTTP or HTTPS origin and rerun the installer.",
        );
    };
    let path = token_file.display();
    let pair = match read(&url) {
        Ok(Some(pair)) if !pair.token().starts_with('\u{feff}') => pair,
        Ok(Some(_)) => {
            return failed(format!(
                "The client token file {path} starts with a UTF-8 byte-order mark. Write it without one and rerun the installer."
            ));
        }
        Ok(None) => {
            return failed(format!(
                "The client token file {path} holds no token. Supply a valid token file and rerun the installer."
            ));
        }
        // Its own text names the file, both addresses and the fix.
        Err(OpenError::Elsewhere(refusal)) => return failed(refusal.to_string()),
        Err(OpenError::Unusable(reason)) => {
            return failed(format!(
                "The client token file {path} could not be used ({reason}). Repair it and rerun the installer."
            ));
        }
    };
    match probe(&pair).await {
        Ok(()) => json!({"status": "ready"}),
        Err(error) => {
            let mut report = failed(error.to_string());
            if let Some(failure) = error.credential_check() {
                report["credential_check"] = json!(failure.label());
            }
            report
        }
    }
}

// -- board --------------------------------------------------------------------

fn board(daemon_url: &str, token_path: Option<&str>) -> String {
    let pair = match token_path {
        Some(path) => match bank_store::open(daemon_url, Path::new(path)) {
            Ok(pair) => pair,
            Err(OpenError::Elsewhere(refusal)) => return format!("off - {refusal}"),
            Err(OpenError::Unusable(_)) => {
                return "off - the client token file is missing, unsafe or malformed".to_owned();
            }
        },
        // The token of this computer's own bank.
        None => match env(SOURCE_ENV) {
            Some(token) => {
                if let Err(why) = crate::cli::update::own_address(daemon_url, None) {
                    return format!("off - {why}");
                }
                Some(bank_store::given(daemon_url, &token))
            }
            None => None,
        },
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return "off - daemon unreachable".to_owned();
    };
    runtime.block_on(crate::cli::connect::net::board_line(pair.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The report for a settings file holding `text`, which must stay as it is.
    fn guard_of(text: &str, url: Option<&str>) -> Value {
        let path =
            std::env::temp_dir().join(format!("installer-guard-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, text).unwrap();
        let report = gemini_guard(&path, url);
        let kept = std::fs::read(&path).unwrap() == text.as_bytes();
        std::fs::remove_file(&path).unwrap();
        assert!(kept);
        report
    }

    #[test]
    fn gemini_guard_reads_the_guard_and_the_credential_of_its_own_entry_only() {
        let entry = |env: Value| {
            json!({"mcpServers": {
                "other": {"env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1", "PSEUDOLIFE_MCP_TOKEN": "synthetic-other"}},
                "pseudolife-memory": {"command": "pseudolife-mcp", "env": env}
            }})
            .to_string()
        };
        for (env, status, credential) in [
            (
                json!({"PSEUDOLIFE_MCP_NO_SPAWN": "1"}),
                "enabled",
                "missing",
            ),
            (json!({}), "absent", "missing"),
            (
                json!({"PSEUDOLIFE_MCP_NO_SPAWN": "\u{1c}1"}),
                "absent",
                "missing",
            ),
            (
                json!({"PSEUDOLIFE_MCP_NO_SPAWN": "1", TOKEN_KEY: "synthetic-bearer"}),
                "enabled",
                "configured",
            ),
        ] {
            assert_eq!(
                guard_of(&entry(env.clone()), None),
                json!({"status": status, "entry": "stdio", "command": "pseudolife-mcp",
                    "bank": "unnamed", "credential": credential}),
                "{env}"
            );
        }
        let odd = guard_of(&entry(json!({"PSEUDOLIFE_MCP_NO_SPAWN": 1})), None);
        assert_eq!(odd["status"], "not-verified");
        assert_eq!(odd["entry"], "stdio");
    }

    #[test]
    fn gemini_guard_says_none_only_for_a_file_that_certainly_has_no_entry() {
        let missing = std::env::temp_dir().join(format!("absent-{}.json", uuid::Uuid::new_v4()));
        assert_eq!(gemini_guard(&missing, None)["entry"], "none");
        for text in [
            "{}",
            r#"{"mcpServers": null}"#,
            r#"{"mcpServers": {"other": {"command": "x"}}}"#,
            "{\n  // a comment\n}",
        ] {
            assert_eq!(guard_of(text, None)["entry"], "none", "{text}");
        }
        for (text, reason) in [
            ("", "EOF while parsing a value at line 1"),
            (
                "{\n  /* a\n b */ \"theme\": \"x\",\n}",
                "at line 4 column 1",
            ),
            ("[]", "not a JSON object"),
            (r#"{"mcpServers": []}"#, "mcpServers is not an object"),
            (
                r#"{"mcpServers": {"pseudolife-memory": null}}"#,
                "entry is not an object",
            ),
            (
                r#"{"mcpServers": {"pseudolife-memory": {"env": {"PSEUDOLIFE_MCP_TOKEN": "synthetic"}}}}"#,
                "neither a command nor an address",
            ),
        ] {
            let report = guard_of(text, None);
            assert_eq!(report["entry"], "unreadable", "{text}");
            let recovery = report["recovery"].as_str().unwrap();
            assert!(recovery.contains(reason), "{recovery}");
            assert!(recovery.contains("left as it is"), "{recovery}");
            assert!(!recovery.contains("synthetic"), "{recovery}");
        }
        // A folder in the file's place is not "no file".
        assert_eq!(
            gemini_guard(&std::env::temp_dir(), None)["entry"],
            "unreadable"
        );
    }

    #[test]
    fn gemini_guard_reads_comments_and_tells_which_bank_an_entry_names() {
        let here = Some("http://127.0.0.1:8765");
        let commented = r#"{
  // Local registration, see "docs" /* not open
  "note": "http://example.com/*", /* two
  lines */ "mcpServers": {"pseudolife-memory": {"command": "C:\\x\\", "env": {
    "PSEUDOLIFE_MCP_NO_SPAWN": "1", "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765/"}}}
} // end"#;
        let report = guard_of(commented, here);
        assert_eq!(report["status"], "enabled");
        assert_eq!(report["command"], r"C:\x\");
        assert_eq!(report["bank"], "this");
        for (entry, kind, bank) in [
            (
                json!({"httpUrl": "http://127.0.0.1:8765/mcp"}),
                "http",
                "this",
            ),
            (
                json!({"url": "https://bank.example.com/mcp", "type": "http"}),
                "http",
                "other",
            ),
            (
                json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com"}}),
                "stdio",
                "other",
            ),
            (json!({"command": "x"}), "stdio", "unnamed"),
        ] {
            let text = json!({"mcpServers": {"pseudolife-memory": entry}}).to_string();
            let report = guard_of(&text, here);
            assert_eq!(report["entry"], kind, "{text}");
            assert_eq!(report["bank"], bank, "{text}");
        }
    }

    #[tokio::test]
    async fn installer_verification_reports_the_rejected_current_credential_without_exposing_it() {
        let token = "fixture-bearer";
        let report = verify_token("https://daemon.example.com/", Path::new("current.token"), |url| Ok(Some(bank_store::given(url, token))), async |pair| {
            assert_eq!(pair.url(), "https://daemon.example.com");
            assert!(pair.token() == token);
            Err(crate::setup::codex::SetupError("The installer credential was not accepted by the configured daemon. Supply a token accepted by that daemon, then rerun the installer.")
                .with_credential_check(codex::CredentialCheckFailure::Refused))
        }).await;
        assert_eq!(report["status"], "failed");
        assert_eq!(report["credential_check"], "refused");
        assert!(
            report["recovery"]
                .as_str()
                .unwrap()
                .contains("credential was not accepted")
        );
        assert!(!report.to_string().contains(token));
    }

    #[tokio::test]
    async fn installer_verification_checks_inputs_before_probing() {
        let path = Path::new("fixture token.txt");
        let valid = verify_token(
            "https://daemon.example.com",
            path,
            |url| Ok(Some(bank_store::given(url, "fixture"))),
            async |_| Ok(()),
        )
        .await;
        assert_eq!(valid, json!({"status":"ready"}));
        let bad_origin = verify_token(
            "https://daemon.example.com/path",
            path,
            |url| Ok(Some(bank_store::given(url, "fixture"))),
            async |_| panic!("an invalid daemon origin reached the probe"),
        )
        .await;
        assert_eq!(bad_origin["status"], "failed");
        for (token, reason) in [
            (Ok(Some("\u{feff}synthetic-bearer")), "byte-order mark"),
            (Ok(None), "holds no token"),
            (
                Err(OpenError::Unusable(crate::credentials::CredentialError(
                    "fixture read failure",
                ))),
                "fixture read failure",
            ),
        ] {
            let report = verify_token(
                "https://daemon.example.com",
                path,
                |url| token.map(|token| token.map(|token| bank_store::given(url, token))),
                async |_| panic!("an invalid file token reached the probe"),
            )
            .await;
            assert_eq!(report["status"], "failed");
            let recovery = report["recovery"].as_str().unwrap();
            assert!(recovery.contains("fixture token.txt"));
            assert!(recovery.contains(reason));
            assert!(!recovery.contains("synthetic-bearer"));
        }
    }

    #[test]
    fn the_token_map_reads_as_python_parse_token_map() {
        let pairs = super::parse_token_map(
            " a:b:Alice , bad, :x, t:, d:default, m:Maintainer, a:b:bob, c:Carol",
        );
        assert_eq!(
            pairs,
            vec![
                ("a:b".to_owned(), "alice".to_owned()),
                ("c".to_owned(), "carol".to_owned())
            ]
        );
    }

    #[test]
    fn a_printed_registration_names_an_address_only_as_a_whole() {
        let printed = |url: &str| {
            format!(
                "pseudolife-memory:\n  Type: stdio\n  Environment:\n    PSEUDOLIFE_MCP_DAEMON_URL={url}\n    PSEUDOLIFE_MCP_NO_SPAWN=1\n"
            )
        };
        for (held, asked, named) in [
            ("http://bank.example:8765", "http://bank.example:8765", true),
            (
                "http://bank.example:8765/",
                "HTTP://Bank.Example:8765",
                true,
            ),
            ("https://bank.example", "https://bank.example:443", true),
            ("http://bank.example:8765", "http://bank.example:876", false),
            ("http://bank.example:8765", "http://bank.example", false),
            ("http://127.0.0.1:8765", "http://127.0.0.1:87", false),
        ] {
            assert_eq!(
                names_address(&printed(held), asked),
                named,
                "{held} {asked}"
            );
        }
        assert!(names_address(
            "Type: http\nURL: http://bank.example:8765/mcp",
            "http://bank.example:8765"
        ));
        assert!(!names_address("", "http://bank.example:8765"));
    }

    #[test]
    fn base64url_matches_python_token_urlsafe_alphabet_and_length() {
        assert_eq!(base64url(&[0xfb, 0xff, 0xbf]), "-_-_");
        assert_eq!(base64url(&[0u8; 32]).len(), 43);
        assert_eq!(base64url(b"f"), "Zg");
    }

    #[test]
    fn active_value_takes_the_last_assignment_and_strips_cr() {
        let text = "PSEUDOLIFE_MCP_TOKEN=one\r\nOTHER=x\r\nPSEUDOLIFE_MCP_TOKEN= two \r\n";
        assert_eq!(active_value(text, TOKEN_KEY), "two");
        assert_eq!(active_value("# PSEUDOLIFE_MCP_TOKEN=x\n", TOKEN_KEY), "");
    }

    #[test]
    fn options_refuse_repeats_and_unknown_names() {
        let args = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(parse(&args(&["--path", "a", "--path", "b"]), &["path"]).is_err());
        assert!(parse(&args(&["--bogus", "a"]), &["path"]).is_err());
        let o = parse(
            &args(&["--set", "A=1", "--set=B=2", "--config", "c"]),
            &["config", "set"],
        )
        .unwrap();
        assert_eq!(o.sets, vec!["A=1", "B=2"]);
        assert_eq!(o.get("config"), Some("c"));
    }
}
