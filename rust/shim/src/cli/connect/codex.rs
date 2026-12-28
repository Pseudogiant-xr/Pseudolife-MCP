//! The Codex rows of `connect`: Codex's `config.toml` is read and written
//! only through Codex's own versioned app-server (`setup::codex`), never as
//! text, so a project or managed layer is never flattened into the user
//! layer. Two rows: the registration (`[mcp_servers.pseudolife-memory.env]`)
//! and the hooks' connection file beside it.
use super::discover::{self, Ctx, Edits, Row};
use super::login::{Held, Use};
use super::pair::{Layer, Over, shown};
use super::pyjson::{Dict, J};
use super::{DEFAULT_URL, FILE_KEY, Refusal, SERVER, TOKEN_KEY, URL_KEY, paths};
use crate::cli::entries;
use crate::cli::entries::codex_projects::{self, passed_on};
use crate::setup::codex::{self as setup, Rpc, SetupError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Opens Codex's app-server for a Codex home, from an empty directory.
#[allow(async_fn_in_trait)]
pub(super) trait Opener {
    type Client: Rpc;
    async fn open(&self, home: &Path, cwd: &Path) -> Result<Self::Client, SetupError>;
    /// Stop the app-server and wait for it, so its cwd can be removed.
    async fn close(&self, client: Self::Client) {
        drop(client);
    }
}

/// The real Codex on PATH (or `CODEX_CLI_PATH`).
pub(super) struct AppServer;
/// The unit tests give it a stand-in (`kill_tests.rs`).
#[cfg(not(test))]
impl Opener for AppServer {
    type Client = setup::Client;
    async fn open(&self, home: &Path, cwd: &Path) -> Result<setup::Client, SetupError> {
        let executable = setup::resolve_codex()?;
        setup::Client::open(&executable, home, cwd).await
    }
    async fn close(&self, mut client: setup::Client) {
        client.close().await;
    }
}

/// What the registration holds. Codex gives its server these variables and
/// those that `env_vars` forwards, and an entry that is completed in that way
/// is refused before this counts. So one without an address is for the default
/// one.
fn held(env: Option<&serde_json::Map<String, Value>>) -> Held {
    let value = |key: &str| env.and_then(|env| env.get(key));
    let text = |key: &str| value(key).and_then(Value::as_str);
    let address = match value(URL_KEY) {
        None => Some(DEFAULT_URL),
        Some(_) => text(URL_KEY),
    };
    Held::new(address, text(FILE_KEY), text(TOKEN_KEY))
}

/// The plan with the login that was decided for Codex, and what its
/// registration gets. `addressed` is a project of [`Projects`]. `Err(Ok(why))`:
/// it stays as it is.
fn plan_for(
    ctx: &Ctx,
    config: &Value,
    home: &Path,
    addressed: Option<&str>,
) -> Result<(setup::ConnectionPlan, Use), Result<String, SetupError>> {
    let user = setup::user_config(config, home).map_err(Err)?;
    let env = user.config["mcp_servers"][SERVER]["env"].as_object();
    let held = held(env);
    if held.has_variable() {
        return Err(Ok(discover::from_a_variable(ctx)));
    }
    let names = env.into_iter().flatten().map(|(name, _)| name.as_str());
    if entries::other_spelling(names, cfg!(windows)) {
        return Err(Ok(discover::another_spelling()));
    }
    if let Some(why) = discover::half_a_path(&held, ctx, "codex") {
        return Err(Ok(why));
    }
    // Codex's setup changes no entry that is completed in this way.
    let missing: Vec<&str> = [URL_KEY, FILE_KEY, TOKEN_KEY]
        .into_iter()
        .zip(passed_on(&config["config"]))
        .filter(|(key, passed)| *passed && env.is_none_or(|env| !env.contains_key(*key)))
        .map(|(key, _)| key)
        .collect();
    if !missing.is_empty() {
        return Err(Ok(format!(
            "it takes {} from what Codex itself inherits, so connect leaves it alone. Take that out of `env_vars` in its entry, then run connect again",
            missing.join(" and ")
        )));
    }
    if let Some(why) = addressed.and_then(|project| addressed_in(env, project)) {
        return Err(Ok(why));
    }
    let login = ctx.logins.of("codex", &held);
    let with = |file: Option<&Path>| {
        setup::plan_replace(config, home, &ctx.url, file, ctx.remote).map_err(Err)
    };
    let plan = match &login {
        Use::Stay => return Err(Ok(ctx.logins.reason("codex", &held))),
        Use::Keep => with(None)?,
        // What a code brings is not in that file yet, and half a path is not one
        // to compare with.
        Use::File(file) if ctx.logins.gets_new_login("codex") || held.half_path().is_some() => {
            let file = Path::new(file);
            setup::plan_new_login(config, home, &ctx.url, file, ctx.remote).map_err(Err)?
        }
        Use::File(file) => with(Some(Path::new(file)))?,
        Use::Nothing => {
            setup::plan_without_login(config, home, &ctx.url, ctx.remote).map_err(Err)?
        }
    };
    Ok((plan, login))
}

/// An empty directory for the app-server's `cwd`, so no project layer
/// applies; removed when dropped.
struct EmptyDir(PathBuf);
impl EmptyDir {
    fn new() -> Result<Self, SetupError> {
        let path =
            std::env::temp_dir().join(format!("pseudolife-connect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)
            .map_err(|_| SetupError("A temporary directory for Codex could not be created."))?;
        Ok(Self(path))
    }
}
impl Drop for EmptyDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The Codex home as Codex spells it: the directory of `config.toml`,
/// resolved through links.
fn home_of(config: &Path) -> PathBuf {
    let parent = config.parent().unwrap_or(config).to_path_buf();
    match std::fs::canonicalize(&parent) {
        Ok(resolved) => paths::strip_verbatim(resolved),
        Err(_) => parent,
    }
}

fn to_j(value: &Value) -> J {
    match value {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Number(n) if n.is_i64() || n.is_u64() => J::Int(n.to_string()),
        Value::Number(n) => J::Float(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => J::Str(s.clone()),
        Value::Array(items) => J::List(items.iter().map(to_j).collect()),
        Value::Object(map) => J::Dict(map.iter().map(|(k, v)| (k.clone(), to_j(v))).collect()),
    }
}

fn dict(map: &serde_json::Map<String, Value>) -> Dict {
    map.iter().map(|(k, v)| (k.clone(), to_j(v))).collect()
}

fn text(value: Option<&Value>) -> Option<String> {
    value.map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
}

/// The registration's edits: every key whose value differs, in key order.
fn edits(before: &serde_json::Map<String, Value>, after: &serde_json::Map<String, Value>) -> Edits {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .map(|key| (key.clone(), text(after.get(key))))
        .collect()
}

/// What the projects that the user trusts mean for the user's entry.
struct Projects {
    /// What they put over it.
    over: Over,
    /// What has Codex pass a login on that it inherits.
    takes: Option<String>,
    /// The project that has it pass an address on and names none.
    addressed: Option<String>,
}

/// Codex's own answers for the folders of the trusted projects.
async fn projects(ctx: &Ctx, client: &mut impl Rpc, config: &Value) -> Projects {
    // Two looks are compared, so no limit that only one of them can meet.
    let told = codex_projects::projects(&ctx.starts, client, config, None).await;
    let a_login = |[_, file, token]: [bool; 3]| file || token;
    let mut takes = a_login(passed_on(&config["config"])).then(|| "its entry".to_owned());
    let mut addressed = None;
    let mut found = Vec::new();
    for project in told.found {
        let place = shown(&project.folder);
        let named = Layer::named(project.named);
        if takes.is_none() && !named.has_login() && a_login(project.passes_on) {
            takes = Some(format!("the project {place}"));
        }
        if addressed.is_none() && project.passes_on[0] && named.values()[0].is_none() {
            addressed = Some(place.clone());
        }
        found.push((place, named));
    }
    Projects {
        over: Over::of_codex(found, told.unread),
        takes,
        addressed,
    }
}

/// Why an entry without an address is not for the default one: in the project
/// `addressed`, Codex passes on the one that it inherits.
fn addressed_in(env: Option<&serde_json::Map<String, Value>>, addressed: &str) -> Option<String> {
    if env.is_some_and(|env| env.contains_key(URL_KEY)) {
        return None;
    }
    Some(format!(
        "in the project {addressed} it takes {URL_KEY} from what Codex itself inherits, so connect leaves it alone. Give that project's entry an address and a token file of its own, then run connect again"
    ))
}

/// Why the user's entry cannot change as `plan` says.
fn held_up(ctx: &Ctx, over: &Over, plan: &setup::ConnectionPlan) -> Option<String> {
    if plan.env() == plan.previous_env() {
        return None;
    }
    let before = Layer::of(&dict(plan.previous_env()));
    let mut after = Layer::of(&dict(plan.env()));
    if !ctx.logins.looked() && after.address() != before.address() {
        after = after.with_another_login();
    }
    over.holds(&before, &after)
}

/// `connect_cli._codex_rows`.
pub(super) async fn rows(ctx: &Ctx, opener: &impl Opener) -> Result<Vec<Row>, Refusal> {
    let path = paths::codex_config()?;
    // Only Codex's own file: another client's unreadable configuration must
    // not read as "no Codex registration" (Codex review).
    let found =
        crate::runtime::registrations::find_selected_registrations(|client| client == "codex");
    let command = match found {
        Ok(found) => found
            .into_iter()
            .find(|registration| registration.client == "codex")
            .map(|registration| registration.command),
        Err(cause) => {
            return Ok(vec![discover::manual(
                "codex",
                "registration",
                Some(&path),
                Some(SERVER),
                format!(
                    "the Codex configuration could not be read ({cause}); repair {} and run connect again",
                    paths::show(&path)?
                ),
            )?]);
        }
    };
    rows_for(ctx, &path, command, opener).await
}

/// The rows for the Codex `config.toml` at `path`, whose shim registration
/// (if any) runs `command`.
pub(super) async fn rows_for(
    ctx: &Ctx,
    path: &Path,
    command: Option<String>,
    opener: &impl Opener,
) -> Result<Vec<Row>, Refusal> {
    let path = path.to_path_buf();
    let Some(command) = command else {
        ctx.note(format!("codex: {}", path.display()), String::new());
        return unregistered(ctx, &path);
    };
    let home = home_of(&path);
    let connection = setup::connection_path(&home);
    let manual = |reason: &str| -> Result<Vec<Row>, Refusal> {
        Ok(vec![discover::manual(
            "codex",
            "registration",
            Some(&path),
            Some(SERVER),
            format!(
                "{reason} Edit [mcp_servers.{SERVER}.env] where it is set, and {} to match",
                paths::show(&connection)?
            ),
        )?])
    };
    let planned = async {
        let cwd = EmptyDir::new().map_err(Err)?;
        let mut client = opener.open(&home, &cwd.0).await.map_err(Err)?;
        let result = async {
            let config = client
                .rpc("config/read", json!({"includeLayers": true, "cwd": cwd.0}))
                .await
                .map_err(Err)?;
            let user = setup::user_config(&config, &home).map_err(Err)?;
            ctx.note(format!("codex: {}", path.display()), {
                let mut entry = user.config["mcp_servers"][SERVER].clone();
                entry.sort_all_objects();
                entry.to_string()
            });
            // A managed layer or a project's can decide over it. Codex gives
            // these in another order each time.
            let mut effect = config["config"]["mcp_servers"][SERVER].clone();
            effect.sort_all_objects();
            ctx.note(
                "codex: its settings in effect".to_owned(),
                effect.to_string(),
            );
            let recorded = setup::read_connection(&connection);
            ctx.note(
                format!("codex: {}", connection.display()),
                format!("{:?}", recorded.as_ref().ok()),
            );
            let Projects {
                over,
                takes,
                addressed,
            } = projects(ctx, &mut client, &config).await;
            for (who, text) in over.seen() {
                ctx.note(who, text);
            }
            ctx.note(
                "codex: what it passes on".to_owned(),
                format!("{takes:?} {addressed:?}"),
            );
            *ctx.codex_takes_a_login.borrow_mut() = takes;
            // Its own reason, before there is a choice for Codex to give one.
            let recorded = recorded.map_err(Err)?;
            let (plan, login) = plan_for(ctx, &config, &home, addressed.as_deref())?;
            let stays = held_up(ctx, &over, &plan);
            Ok::<_, Result<String, SetupError>>((plan, login, recorded, stays))
        }
        .await;
        opener.close(client).await;
        result
    };
    let (plan, login, recorded) = match planned.await {
        Ok((plan, .., Some(why))) => {
            let mut stays =
                discover::manual("codex", "registration", Some(&path), Some(SERVER), why)?;
            stays.held_up = true;
            stays.held = Some(held(Some(plan.previous_env())));
            return Ok(vec![stays]);
        }
        Ok((plan, login, recorded, None)) => (plan, login, recorded),
        Err(Ok(why)) => {
            return Ok(vec![discover::manual(
                "codex",
                "registration",
                Some(&path),
                Some(SERVER),
                why,
            )?]);
        }
        Err(Err(error)) => return manual(&error.to_string()),
    };
    let (old_url, old_file) = recorded
        .clone()
        .map_or((None, None), |(u, f)| (Some(u), Some(f)));
    let connected = Held::new(old_url.as_deref(), old_file.as_deref(), None);
    if ctx.logins.is_apart(&connected) {
        return Ok(vec![discover::manual(
            "codex",
            "connection",
            Some(&connection),
            None,
            format!(
                "what its hooks use {}. Codex changes both together, so it stays as it is",
                ctx.logins.reason("codex", &connected)
            ),
        )?]);
    }
    let shown = plan.env().clone();
    let before = dict(plan.previous_env());
    let after = dict(&shown);
    let row_edits = edits(plan.previous_env(), &shown);
    let mut notes = discover::notes(&before, ctx, &row_edits, Some(&command));
    let literal = plan
        .previous_env()
        .get(TOKEN_KEY)
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && !plan.previous_env().contains_key(FILE_KEY))
        .filter(|_| login == Use::Keep)
        .map(str::to_owned);
    if literal.is_some() {
        notes.push(format!(
            "its literal {TOKEN_KEY} moves into Codex's token copy {}, as the Codex credential writer does",
            paths::show(&setup::token_copy_path(&home))?
        ));
    }
    let mut registration_row = discover::row(
        "codex",
        "registration",
        Some(&path),
        Some(SERVER),
        if row_edits.is_empty() {
            "current"
        } else {
            "change"
        },
    )?;
    registration_row.changes = discover::changes(&before, &row_edits)?;
    registration_row.notes = notes;
    registration_row.held = Some(held(Some(plan.previous_env())));
    registration_row.codex = Some(home.clone());
    registration_row.codex_after = Some(shown.clone());
    registration_row.credential = Some(match &literal {
        Some(token) => Some(super::Cred::Literal(token.clone())),
        None => discover::credential(&after)?,
    });
    let target = shown
        .get(FILE_KEY)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut connection_changes = Vec::new();
    if old_url.as_deref() != Some(ctx.url.as_str()) {
        let shown = old_url.as_deref().map(super::url::shown).transpose()?;
        connection_changes.push(("daemon_url".to_owned(), shown, Some(ctx.url.clone())));
    }
    if old_file.as_deref() != Some(target.as_str()) {
        connection_changes.push(("token_file".to_owned(), old_file, Some(target.clone())));
    }
    let mut connection_row = discover::row(
        "codex",
        "connection",
        Some(&connection),
        None,
        if connection_changes.is_empty() {
            "current"
        } else {
            "change"
        },
    )?;
    connection_row.changes = connection_changes;
    connection_row.held = Some(connected);
    connection_row.notes = vec!["read by the plugin hooks in Codex context".to_owned()];
    connection_row.codex = Some(home);
    Ok(vec![registration_row, connection_row])
}

/// No Codex registration of the shim: a url server is manual, an
/// unreadable file that names the server is manual, anything else absent.
fn unregistered(ctx: &Ctx, path: &Path) -> Result<Vec<Row>, Refusal> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    if text.is_empty() {
        return Ok(vec![discover::absent("codex", ctx)?]);
    }
    match text.parse::<toml::Table>() {
        Ok(data) => {
            let server = data
                .get("mcp_servers")
                .and_then(toml::Value::as_table)
                .and_then(|servers| servers.get(SERVER));
            if server.is_some_and(toml::Value::is_table) {
                return Ok(vec![discover::manual(
                    "codex",
                    "registration",
                    Some(path),
                    Some(SERVER),
                    "not a stdio registration of the shim (a url server); connect rewrites only the shim's own. Re-register it with codex mcp add".to_owned(),
                )?]);
            }
        }
        Err(_) if text.contains(&format!("mcp_servers.{SERVER}")) => {
            return Ok(vec![discover::manual(
                "codex",
                "registration",
                Some(path),
                Some(SERVER),
                format!(
                    "config.toml is not valid TOML here; edit [mcp_servers.{SERVER}.env] by hand"
                ),
            )?]);
        }
        Err(_) => {}
    }
    Ok(vec![discover::absent("codex", ctx)?])
}

/// One transaction through the app-server for both Codex rows. The
/// registration's address and token file change in one write, then the hooks'
/// connection file does; each is a whole pair of its own, so a run that stops
/// between the two leaves both working. A failure compensates itself.
pub(super) async fn apply(
    ctx: &Ctx,
    rows: &mut [&mut Row],
    opener: &impl Opener,
) -> Result<(), super::Written> {
    let home = rows[0].codex.clone().expect("a Codex row");
    let (had, expected) = rows
        .iter()
        .find_map(|row| Some((row.held.clone()?, row.codex_after.clone()?)))
        .expect("the registration row's planned environment");
    let connected = rows
        .iter()
        .find(|row| row.place == "connection")
        .and_then(|row| row.held.clone());
    let failed = |reason: String| super::Written::Failed {
        reason,
        events: Vec::new(),
    };
    let cwd = EmptyDir::new().map_err(|error| failed(error.to_string()))?;
    let mut client = opener
        .open(&home, &cwd.0)
        .await
        .map_err(|error| failed(error.to_string()))?;
    let outcome = async {
        let read = client
            .rpc("config/read", json!({"includeLayers": true, "cwd": cwd.0}))
            .await
            .map_err(|error| failed(error.to_string()))?;
        // What was shown, confirmed and verified is what is written: a
        // configuration changed since the plan is refused untouched.
        let plan = match plan_for(ctx, &read, &home, None) {
            Ok((plan, _)) if *plan.env() == expected && held(Some(plan.previous_env())) == had => {
                plan
            }
            Ok(_) | Err(Ok(_)) => return Err(super::Written::Changed),
            Err(Err(error)) => return Err(failed(error.to_string())),
        };
        ctx.starts.forget();
        let Projects {
            over,
            takes,
            addressed,
        } = projects(ctx, &mut client, &read).await;
        let not_its_own =
            addressed.and_then(|project| addressed_in(Some(plan.previous_env()), &project));
        if let Some(why) = not_its_own.or_else(|| held_up(ctx, &over, &plan)) {
            return Err(failed(why));
        }
        // An entry that names a login has no use for another one.
        if !Layer::of(&dict(plan.env())).has_login()
            && plan.env() != plan.previous_env()
            && let Some(place) = takes
        {
            return Err(failed(discover::passes_a_login_on(ctx, &place)));
        }
        // The hooks' connection is the other half of what was shown.
        let connection = setup::read_connection(&setup::connection_path(&home))
            .map_err(|error| failed(error.to_string()))?;
        let now = connection.clone().unwrap_or_default();
        if connected.is_some_and(|seen| seen != Held::new(Some(&now.0), Some(&now.1), None)) {
            return Err(super::Written::Changed);
        }
        setup::apply_replace_detailed(&mut client, &cwd.0, plan.over(connection))
            .await
            .map(|applied| applied.report().clone())
            .map_err(|failure| super::Written::Failed {
                reason: failure.reason.to_string(),
                events: failure.rollback.iter().map(to_j).collect(),
            })
    }
    .await;
    opener.close(client).await;
    let report = outcome?;
    let backup = |key: &str| report[key].as_str().map(str::to_owned);
    let created: Vec<String> = report["created"]
        .as_array()
        .map(|items| items.iter().filter_map(text_of).collect())
        .unwrap_or_default();
    let connection_shown = setup::connection_path(&home).to_string_lossy().into_owned();
    for row in rows.iter_mut() {
        if row.place == "registration" {
            row.backup = backup("backup");
            if let Some(token_backup) = backup("token_backup") {
                row.notes.push(format!("token copy backup: {token_backup}"));
            }
        } else {
            row.backup = backup("connection_backup");
            row.created = created.contains(&connection_shown);
        }
    }
    Ok(())
}

fn text_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}
