//! `pseudolife-mcp installer credentials ...`: the installers' board-token
//! plumbing (formerly `ops/client_credentials.py`), with the same
//! subcommands, arguments and JSON reports:
//!
//!   mint --env-file F                 give ops/.env a random PSEUDOLIFE_MCP_TOKEN when it has none
//!   token-file --principal P --path F write one client's owner-only token file
//!   registration-env --config C --set K=V...  add missing keys to a Claude Code registration
//!   claude-settings-env --settings S --token-file T --daemon-url U [--replace]
//!   check-token-file --path F          the shim's own check of a token file
//!   write-token-file --path F          create an owner-only token file from stdin
//!   gemini-guard --config C            inspect the Pseudolife stdio guard and whether it configures a credential
//!   verify-token-file --daemon-url U --token-file T  verify a current install's token without writes
//!   board --daemon-url U [--token-file T]  one line: whether the board is on
//!
//! Token values arrive through PSEUDOLIFE_INSTALLER_TOKEN /
//! PSEUDOLIFE_INSTALLER_TOKENS or stdin, never the command line, and are
//! never printed. Reports are JSON on stdout (`board` prints its line);
//! exit 1 means failed.
use crate::bank_store::{self, OpenError, TokenFor};
use crate::cli::connect::files::{self, Fail, Read as JsonRead, TokenFail};
use crate::cli::connect::pyjson::{self, Dict, J};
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
pub(super) const USAGE: &str = "usage: pseudolife-mcp installer credentials mint --env-file F | token-file --principal P --path F | registration-env --config C [--set K=V]... | claude-settings-env --settings S --token-file T --daemon-url U [--replace] | check-token-file --path F | write-token-file --path F | antigravity --config C --command P --daemon-url U (--path P | --token-file T) | gemini-guard --config C | verify-token-file --daemon-url U --token-file T | board --daemon-url U [--token-file T]";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Parsed `--name value` options (repeatable `--set`, flag `--replace`).
#[derive(Default, Debug)]
struct Options {
    values: Vec<(String, String)>,
    sets: Vec<String>,
    replace: bool,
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
        if name == "replace" {
            options.replace = true;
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
    match error {
        Fail::Helper(message) => failed(message),
        Fail::Name(name) => failed(format!(
            "{name} while writing; check the target's permissions, then re-run"
        )),
    }
}

/// Arguments follow `installer credentials`.
pub(super) fn run(args: &[String]) -> u8 {
    let Some((command, rest)) = args.split_first() else {
        return usage("expected a credentials step");
    };
    let allowed: &[&str] = match command.as_str() {
        "mint" => &["env-file"],
        "token-file" => &["principal", "path"],
        "registration-env" => &["config", "set"],
        "claude-settings-env" => &["settings", "token-file", "daemon-url", "replace"],
        "check-token-file" | "write-token-file" => &["path"],
        "antigravity" => &["config", "command", "daemon-url", "token-file", "path"],
        "gemini-guard" => &["config"],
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
            "registration-env" => {
                registration_env(Path::new(options.need("config")?), &options.sets)?
            }
            "claude-settings-env" => claude_settings_env(
                Path::new(options.need("settings")?),
                options.need("token-file")?,
                options.need("daemon-url")?,
                options.replace,
            ),
            "check-token-file" => check_token_file(Path::new(options.need("path")?)),
            "write-token-file" => write_token_file(Path::new(options.need("path")?)),
            "antigravity" => {
                antigravity(&options).unwrap_or_else(|why| failed(antigravity_recovery(why)))
            }
            "gemini-guard" => gemini_guard(Path::new(options.need("config")?)),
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
        Err(error) => return fail_value(Fail::Name(files::os_error_name(&error))),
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

/// `PSEUDOLIFE_MCP_TOKENS` (`token:principal,...`) as Python's
/// `parse_token_map` reads it: ordered `(token, principal)` pairs, the
/// principal lowercased, malformed entries and the reserved `default` and
/// `maintainer` principals skipped, the first of a duplicated token kept.
pub(in crate::cli) fn parse_token_map(raw: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in raw.split(',') {
        // rpartition: principals cannot contain ":", tokens may.
        let Some((token, name)) = part.trim().rsplit_once(':') else {
            continue;
        };
        let (token, name) = (token.trim(), name.trim().to_lowercase());
        if token.is_empty() || name.is_empty() || name == "default" || name == "maintainer" {
            continue;
        }
        if !pairs.iter().any(|(t, _)| t == token) {
            pairs.push((token.to_owned(), name));
        }
    }
    pairs
}

/// This client's own entry in the token map, else the singular token.
fn principal_token(principal: &str) -> Result<Option<String>, String> {
    if let Some(raw) = env(MAP_SOURCE_ENV).filter(|r| !r.trim().is_empty()) {
        let wanted = principal.to_lowercase();
        let mut matches: Vec<String> = parse_token_map(&raw)
            .into_iter()
            .filter(|(_, name)| *name == wanted)
            .map(|(token, _)| token)
            .collect();
        if matches.len() > 1 {
            return Err(format!(
                "the daemon token map holds {} tokens for principal '{principal}'; keep exactly one",
                matches.len()
            ));
        }
        if let Some(token) = matches.pop() {
            return Ok(Some(token));
        }
    }
    Ok(env(SOURCE_ENV))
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
    let Some(J::Dict(servers)) = pyjson::get_mut(&mut data, "mcpServers") else {
        return Ok(json!({"status": "absent", "backup": null}));
    };
    let Some(J::Dict(entry)) = pyjson::get_mut(servers, SERVER) else {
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
    let additions: Vec<(String, String)> = wanted
        .into_iter()
        .filter(|(key, _)| {
            !(pyjson::has(&env_block, key) || (key == TOKEN_FILE_KEY && has_credential))
        })
        .collect();
    if additions.is_empty() {
        return Ok(json!({"status": "unchanged", "backup": null}));
    }
    for (key, value) in additions {
        env_block.push((key, J::Str(value)));
    }
    pyjson::set(entry, "env", J::Dict(env_block));
    let backup = match files::backup(config) {
        Ok(backup) => backup,
        Err(error) => return Ok(fail_value(error)),
    };
    if let Err(error) = files::write_json(config, &data) {
        return Ok(fail_value(error));
    }
    Ok(json!({"status": "updated", "backup": backup}))
}

fn claude_settings_env(
    settings: &Path,
    token_path: &str,
    daemon_url: &str,
    replace: bool,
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
    let backup = |path: &Path| -> Result<Option<String>, Value> {
        if existed {
            files::backup(path).map(Some).map_err(fail_value)
        } else {
            Ok(None)
        }
    };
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
        let saved = match backup(settings) {
            Ok(saved) => saved,
            Err(report) => return report,
        };
        for (key, value) in wanted {
            pyjson::set(&mut env_block, key, J::Str(value.to_owned()));
        }
        pyjson::set(&mut data, "env", J::Dict(env_block));
        if let Err(error) = files::write_json(settings, &data) {
            return fail_value(error);
        }
        return json!({"status": "updated", "backup": saved, "changed": changed});
    }
    if pyjson::get(&env_block, TOKEN_KEY).is_some_and(J::truthy)
        || pyjson::get(&env_block, TOKEN_FILE_KEY).is_some_and(J::truthy)
    {
        return json!({"status": "kept", "backup": null});
    }
    let saved = match backup(settings) {
        Ok(saved) => saved,
        Err(report) => return report,
    };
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
    pyjson::set(&mut data, "env", J::Dict(env_block));
    if let Err(error) = files::write_json(settings, &data) {
        return fail_value(error);
    }
    json!({"status": "updated", "backup": saved})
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

fn write_token_file(path: &Path) -> Value {
    let target: PathBuf =
        crate::credentials::absolute_expanded(path).unwrap_or_else(|_| path.to_path_buf());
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

/// What the installers print when the step stops.
fn antigravity_recovery(why: String) -> String {
    if why.starts_with(CUSTOM_ENTRY) {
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
    let custom = &match supplied {
        // A pairing code is spent by now, and this file exists.
        Some(file) if !file.is_empty() => format!(
            "{CUSTOM_ENTRY}, with --token-file {} (PowerShell: -TokenFile) in place of a pairing code or --read-token.",
            crate::cli::update::seams::quote(file)
        ),
        _ => format!("{CUSTOM_ENTRY}."),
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
    if let Err(error) = super::codex_config::retry_sharing(|| {
        registrations::check_antigravity_recovery(config)?;
        registrations::write_antigravity(config, before.as_deref().unwrap_or_default(), &after)
    }) {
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

fn gemini_guard(path: &Path) -> Value {
    let inspect = || {
        if !files::is_file(path).ok()? {
            return None;
        }
        let bytes = registrations::read_optional(path).ok()??;
        let config = registrations::json_bytes(&bytes).ok()?;
        let registration = config.get("mcpServers")?.get(SERVER)?.as_object()?;
        let Some(env) = registration.get("env") else {
            return Some(("absent", "missing"));
        };
        let env = env.as_object()?;
        let guard = match env.get(codex::NO_SPAWN_KEY) {
            Some(value) => Some(value.as_str()?),
            None => None,
        };
        let status = if crate::lifecycle::spawn_disabled(guard) {
            "enabled"
        } else {
            "absent"
        };
        let credential = if [TOKEN_KEY, TOKEN_FILE_KEY].iter().any(|key| {
            env.get(*key)
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty())
        }) {
            "configured"
        } else {
            "missing"
        };
        Some((status, credential))
    };
    match inspect() {
        Some((status, credential)) => json!({"status": status, "credential": credential}),
        None => json!({"status": "not-verified"}),
    }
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
        None => env(SOURCE_ENV).map(|token| bank_store::given(daemon_url, &token)),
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

    #[test]
    fn gemini_guard_inspects_only_the_pseudolife_registration_and_preserves_the_file() {
        let root = std::env::temp_dir().join(format!("installer-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("settings.json");
        let body = json!({"mcpServers": {
            "other": {"env": {"PSEUDOLIFE_MCP_NO_SPAWN": "0", "PSEUDOLIFE_MCP_TOKEN": "synthetic-other"}},
            "pseudolife-memory": {"command":"pseudolife-mcp","env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}}
        }});
        let bytes = serde_json::to_vec(&body).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let enabled = gemini_guard(&path);
        let unchanged = std::fs::read(&path).unwrap() == bytes;
        let missing = gemini_guard(&root.join("missing.json"));
        let unreadable = gemini_guard(&root);
        let other_only = json!({"mcpServers": {
            "other": {"env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}},
            "pseudolife-memory": {"command":"pseudolife-mcp","env": {}}
        }});
        std::fs::write(&path, serde_json::to_vec(&other_only).unwrap()).unwrap();
        let absent = gemini_guard(&path);
        let mut configured = body;
        configured["mcpServers"]["pseudolife-memory"]["env"][TOKEN_KEY] = json!("synthetic-bearer");
        std::fs::write(&path, serde_json::to_vec(&configured).unwrap()).unwrap();
        let credential = gemini_guard(&path);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(enabled["status"], "enabled");
        assert_eq!(enabled["credential"], "missing");
        assert!(unchanged);
        assert_eq!(missing["status"], "not-verified");
        assert_eq!(unreadable["status"], "not-verified");
        assert_eq!(absent["status"], "absent");
        assert_eq!(
            credential,
            json!({"status": "enabled", "credential": "configured"})
        );
    }

    #[test]
    fn gemini_guard_uses_the_registration_parser_and_shim_predicate() {
        let path =
            std::env::temp_dir().join(format!("installer-guard-{}.json", uuid::Uuid::new_v4()));
        let json = r#"{"mcpServers":{"pseudolife-memory":{"env":{"PSEUDOLIFE_MCP_NO_SPAWN":"1"}}},"extra":NaN}"#;
        std::fs::write(&path, json).unwrap();
        let malformed = gemini_guard(&path);
        std::fs::write(
            &path,
            json.replace("NaN", "null")
                .replace(r#""1""#, r#""\u001c1""#),
        )
        .unwrap();
        let disabled = gemini_guard(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(malformed["status"], "not-verified");
        assert_eq!(disabled["status"], "absent");
    }

    #[test]
    fn gemini_guard_leaves_a_commented_registration_unverified_and_untouched() {
        let path =
            std::env::temp_dir().join(format!("installer-guard-{}.json", uuid::Uuid::new_v4()));
        let settings = r#"{
  // Local registration
  "mcpServers": {"pseudolife-memory": {"env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}}}
}"#;
        std::fs::write(&path, settings).unwrap();
        let result = gemini_guard(&path);
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(result["status"], "not-verified");
        assert_eq!(saved, settings.as_bytes());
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
