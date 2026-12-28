//! Every app's login in the folder of its bank ([`crate::bank_store`]).
//!
//! `update` and the installers run this over every place of every app, every
//! time. An entry that is already right costs nothing; an entry that cannot
//! be changed stays as it is and is named in one line.
//!
//! For one entry the order never changes: read the pair, ask the bank at the
//! entry's own address, store the token file, then change the entry. The
//! earlier token file stays and is never written again, so at every moment,
//! and after an interruption at any point, the entry holds a pair that
//! works, and so does a session that is still open.
//!
//! A token is sent only to the address of the entry it was read from, and
//! never when it is known to be another bank's: this computer's own tokens
//! go to this computer's own bank alone.
use super::codex::Told;
use super::own_bank::Local;
use super::{Entry, Found, Kind, Pair, Place, Replaced, Setting, Whole, json};
use crate::bank_address::Address;
use crate::bank_store::{self, ADDRESS_FILE, App, BankStore, Reason, TokenFor};
use crate::cli::update::schedules::{Task, task_again};
use crate::credentials::full_path_named;
use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};

/// What `/health` says about a bank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct Health {
    /// It asks for a token.
    pub auth: bool,
    /// Its fingerprint, when it has one yet.
    pub bank: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Answer {
    Accepted,
    Refused,
    /// No reply, or one that says nothing about the token.
    Unclear,
}

/// The requests to a bank, so the decisions are tested without a network.
#[allow(async_fn_in_trait)]
pub(in crate::cli) trait Bank {
    /// `None` when nothing healthy answers there.
    async fn health(&self, url: &str) -> Option<Health>;
    async fn accepts(&self, pair: &TokenFor) -> Answer;
    /// The name the bank knows the token under.
    async fn principal(&self, pair: &TokenFor) -> Option<String>;
}

/// The address, the token file and the token that Claude Code's settings name,
/// each `None` when they do not name it at all.
pub(in crate::cli) type Named = [Option<String>; 3];

/// Codex's answer to [`super::codex::ask`].
pub(in crate::cli) type Asked = Pin<Box<dyn Future<Output = Result<Told, String>>>>;

/// Why the settings of Claude Code or of Codex keep the login they have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum HeldUp {
    /// `who` takes it from there and could not go on without it.
    By { who: String, way_out: String },
    /// A file that could name somebody cannot be read, and why.
    Unread(String),
}

/// What became of one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    /// Nothing to do, and nothing to say.
    Quiet,
    Changed(String),
    /// It stays as it is, and the line says why and what to do.
    Left(String),
    /// Nothing answered; the next run tries again.
    Later(String),
}

/// What a run did, one line for each app and bank.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::cli) struct Report {
    pub changed: Vec<String>,
    pub left: Vec<String>,
    pub later: Vec<String>,
}

impl Report {
    pub(in crate::cli) fn is_empty(&self) -> bool {
        self.lines().next().is_none()
    }

    /// All lines, what changed first.
    pub(in crate::cli) fn lines(&self) -> impl Iterator<Item = &String> {
        self.changed.iter().chain(&self.left).chain(&self.later)
    }
}

/// The names that the installers and the token map give the apps.
const APP_NAMES: [&str; 6] = [
    "antigravity",
    "claude-code",
    "claude-desktop",
    "codex",
    "gemini",
    "unattended-update",
];

/// The steps for Google Antigravity, whose entry `connect` does not change.
const ANTIGRAVITY_GUIDE: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/docs/guide/providers.md#gemini-cli";

pub(in crate::cli) fn app_name(app: App) -> &'static str {
    app.name()
}

/// What a person does for the app to use its new login: a session that is
/// open keeps the file it started with.
fn restart(app: App) -> &'static str {
    match app {
        App::Update => "",
        _ => ". Restart it",
    }
}

fn label(app: App) -> &'static str {
    match app {
        App::Antigravity => "Google Antigravity",
        App::ClaudeCode => "Claude Code",
        App::ClaudeDesktop => "Claude Desktop",
        App::Codex => "Codex",
        App::Gemini => "Gemini CLI",
        App::Update => "The scheduled update",
    }
}

/// How an app gets a new login. `tests/app_logins.rs` runs the commands that
/// are for this computer.
pub(in crate::cli) fn pair_again(app: App, url: &str) -> String {
    // The commands take a host's name only in its ASCII spelling.
    let plain = Address::parse(url).ok().filter(|_| !url.is_ascii());
    let url = plain.as_ref().map_or(url, Address::as_str);
    // Brackets are a pattern to some shells.
    let quote = if url.contains('[') { "\"" } else { "" };
    let url = format!("{quote}{url}{quote}");
    match app {
        App::Update => format!(
            "Set it up again from a shell with PSEUDOLIFE_MCP_DAEMON_URL={url} and PSEUDOLIFE_MCP_TOKEN_FILE=<private token file>: pseudolife-mcp update --schedule HH:MM --daemon-url {url}"
        ),
        App::Antigravity => format!(
            "Set it up again for {url} with the numbered steps for Antigravity in {ANTIGRAVITY_GUIDE}"
        ),
        _ => format!(
            "On the bank's computer run `pseudolife-mcp invite <name>`, then here: pseudolife-mcp connect {url} --read-code --client {}",
            app_name(app)
        ),
    }
}

/// Whose token file it is, by where it lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Whose {
    /// In the folder of the entry's address.
    Bank,
    /// Where earlier releases of this client keep their files.
    Client,
    /// Anywhere else: the user's own, who may renew it with other tools.
    User,
}

pub(in crate::cli) struct Folders<'a, B> {
    pub store: BankStore,
    /// `~/.pseudolife-mcp`, where earlier releases put their token files.
    pub earlier: PathBuf,
    /// Codex's own folder for its connection, one level below its home.
    pub codex: PathBuf,
    /// This computer's own bank, asked of Docker by `find` when the first
    /// entry needs to know.
    pub local: OnceCell<Local>,
    pub find: &'a dyn Fn() -> Local,
    /// Who stands in the way when Claude Code's settings go from the first to
    /// the second. It reads the disk at every call.
    pub held_up: &'a dyn Fn(&Named, &Named) -> Option<HeldUp>,
    /// What Codex under this home says, with `true` about its trusted projects
    /// as well.
    pub codex_says: &'a dyn Fn(&Path, bool) -> Asked,
    pub bank: &'a B,
    /// What the banks said in this run, so no token is offered twice.
    pub asked: RefCell<Vec<(TokenFor, Answer)>>,
    /// The apps and banks whose login this run has put into its folder.
    pub settled: RefCell<Vec<(String, Address)>>,
}

impl<B: Bank> Folders<'_, B> {
    /// Look at every place. What is done is in `report` at once, for a caller
    /// that does not wait to the end.
    pub(in crate::cli) async fn run(&self, places: &[Place], report: &Mutex<Report>) {
        // Every app's settings are whole again before the first is looked at.
        for place in places {
            if let Place::Json(place) = place {
                place.finish();
            }
        }
        for place in places {
            let outcome = self.one(place, places).await;
            let mut report = report.lock().unwrap_or_else(PoisonError::into_inner);
            let (lines, line) = match outcome {
                Outcome::Quiet => continue,
                Outcome::Changed(line) => (&mut report.changed, line),
                Outcome::Left(line) => (&mut report.left, line),
                Outcome::Later(line) => (&mut report.later, line),
            };
            // An app with several places for one bank gets one line.
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }

    async fn one(&self, place: &Place, places: &[Place]) -> Outcome {
        let app = place.app();
        let who = who(place);
        let entry = match place.read().await {
            Found::Nothing => return Outcome::Quiet,
            Found::Unreadable(why) => {
                return Outcome::Left(format!("{who}: its settings were not changed: {why}"));
            }
            Found::Entry(entry) => entry,
        };
        if let Whole::Task(task) = &entry.whole {
            return self.task(task).await;
        }
        let left = |why: &str| Outcome::Left(format!("{who}: {why}"));
        let bank_of = |url: &Setting| match url.text() {
            // An HTTP entry's address goes on with the path of its service.
            Some(url) if !entry.implied() => origin(url)
                .and_then(|url| Address::parse(&url).ok())
                .map_or_else(
                    || "its bank".to_owned(),
                    |address| format!("the bank at {address}"),
                ),
            _ => "its bank".to_owned(),
        };
        if entry.kind == Kind::Other {
            return left(
                "its entry has a form this client cannot read, so it was not changed. Nothing to do if the app reaches your bank",
            );
        }
        // The address can come from outside, from a shell for example that this
        // run does not see: nobody is asked with the token, and it stays.
        if entry.url == Setting::Unset {
            return Outcome::Quiet;
        }
        // The file wins over a token in the entry, as in the client itself.
        let file = match &entry.file {
            Setting::Text(file) if !file.is_empty() => file,
            Setting::Other => {
                return left(
                    "the token file in its entry is not a path, so nothing was changed. Nothing to do if the app reaches your bank",
                );
            }
            Setting::Text(_) | Setting::Unset if entry.literal => {
                return left(&format!(
                    "its login for {} is written in its own settings, so it stays there",
                    bank_of(&entry.url)
                ));
            }
            Setting::Text(_) | Setting::Unset => return Outcome::Quiet,
        };
        if [Some(file.as_str()), entry.url.text()]
            .into_iter()
            .flatten()
            .any(|text| text.contains('$'))
        {
            return left(
                "its entry takes its bank or its token file from a variable, so it was not changed. Nothing to do if the app reaches your bank",
            );
        }
        let Some(path) = full_path_named(file) else {
            return left(
                "its token file is not named by a full path, so nothing was changed. Nothing to do if the app reaches your bank",
            );
        };
        let url = match &entry.url {
            Setting::Text(url) => url.clone(),
            Setting::Other | Setting::Unset => {
                return left("the address in its entry is not text, so nothing was changed");
            }
        };
        let Ok(address) = Address::parse(&url) else {
            return left("the address in its entry is not one of a bank, so nothing was changed");
        };
        if shared(place) {
            // Only a repository names this address and this file: nothing is
            // asked there, and the file is not even looked at.
            let stored = path.parent() == Some(self.store.folder(&address).as_path());
            return if stored {
                Outcome::Quiet
            } else {
                left(
                    "its entry is in the project's own .mcp.json, which is never changed. When it no longer reaches its bank, run in that folder: claude mcp remove pseudolife-memory --scope project",
                )
            };
        }
        let whose = self.whose(&path);
        let fits = bank_store::check(&path, &url);
        // A login in the folder of this very address goes nowhere else.
        if !(whose == Whose::Bank && fits.is_ok())
            && let Some(outcome) = self.unsure(place, &entry, &address, whose).await
        {
            return outcome;
        }
        if let Err(refusal) = fits {
            // The bank's folder can hold a login for the app by now.
            if let Some(outcome) = self.instead(place, &entry, &url, &address, places).await {
                return outcome;
            }
            // Never tried: the file names another address, or none it can.
            return left(&match &refusal.stored {
                Some(stored) => format!(
                    "its login is for {stored}, and it is connected to {address}, so nothing is sent. {}",
                    pair_again(app, &url)
                ),
                None => refusal.to_string(),
            });
        }
        // Only a loopback address can be this computer's own bank, so no
        // other one asks Docker.
        if whose == Whose::Bank
            && !(crate::daemon_url::is_loopback(&url) && self.local().may_be(&url))
        {
            return Outcome::Quiet;
        }
        // First the container, which can still be finding its fingerprint:
        // then the answer at this address is not older than that.
        if crate::daemon_url::is_loopback(&url) {
            self.local();
        }
        let Some(health) = self.bank.health(&url).await else {
            return Outcome::Later(format!(
                "{who}: the bank at {address} did not answer, so nothing was changed. The next update tries again"
            ));
        };
        let loopback = crate::daemon_url::is_loopback(&url);
        let own = loopback && self.local().is(&url, &health);
        let reached = own || (loopback && self.local().reached(&url, &health));
        if whose == Whose::Bank && !reached {
            return Outcome::Quiet;
        }
        if !health.auth {
            return left(&format!(
                "the bank at {address} asks for no token, so nothing was changed. There is nothing to do"
            ));
        }
        let turn = Turn {
            place,
            entry: &entry,
            app,
            who: &who,
            url: &url,
            address: &address,
            path: &path,
            health: &health,
            reached,
        };
        // An unusable file is as good as a refused token.
        let held = self.login_in(&url, &path);
        // This computer's own token is never offered to another bank.
        let foreign = !reached
            && held
                .as_ref()
                .is_some_and(|pair| self.local().holds(pair.token()));
        if let Some(pair) = held.as_ref().filter(|_| !foreign) {
            match self.ask(pair).await {
                Answer::Unclear => {
                    return Outcome::Later(format!(
                        "{who}: the bank at {address} did not say whether it accepts the login, so nothing was changed. The next update tries again"
                    ));
                }
                Answer::Accepted if whose != Whose::Client => return Outcome::Quiet,
                Answer::Accepted => {
                    return self
                        .put(&turn, pair, Reason::SamePair)
                        .await
                        .unwrap_or_else(|| {
                            Outcome::Changed(format!(
                                "{who}: its login for {address} is now in the folder of that bank"
                            ))
                        });
                }
                Answer::Refused => {}
            }
        }
        match whose {
            Whose::User if foreign => Outcome::Quiet,
            Whose::User => left(&format!(
                "the bank at {address} does not accept the token in {}. That file is your own, so it was not changed: put the bank's present token into it",
                path.display()
            )),
            _ => match self.in_folder(&turn, places).await {
                (Fit::Free(_), Some(pair)) => self.join(&turn, &pair).await,
                (Fit::Silent, _) => Outcome::Later(format!(
                    "{who}: the bank at {address} did not say whether it accepts the login, so nothing was changed. The next update tries again"
                )),
                (fit, _) if own => self.renew(&turn, held.as_ref(), &fit).await,
                (fit, _) => {
                    self.give_back(&turn, held.as_ref(), foreign, places, fit)
                        .await
                }
            },
        }
    }

    /// The scheduled task of Windows stays as it is, whatever it holds. Its run
    /// ends without an error when its bank refuses the login, so then a line
    /// says it, with the command that sets the task up again.
    async fn task(&self, task: &Task) -> Outcome {
        let parsed = task.url.as_deref().and_then(|url| Address::parse(url).ok());
        let (Some(address), false) = (parsed, task.ended) else {
            return Outcome::Quiet;
        };
        let url = address.to_string();
        let path = task.file.as_deref().and_then(full_path_named);
        let held = match (&path, &task.token) {
            // Not opened for another address than its own.
            (Some(path), _) => self.login_in(&url, path),
            (None, Some(token)) => Some(bank_store::given(&url, token)),
            // None was found, or only one that the user has for another bank,
            // or a file that only the run itself can find.
            (None, None) => return Outcome::Quiet,
        };
        // On a computer without a bank the run updates the apps alone, which
        // needs no login, and the command would make the task for that. Asked
        // before the address: a container can still be finding its fingerprint.
        if !matches!(self.local(), Local::Own(_)) {
            return Outcome::Quiet;
        }
        let loopback = crate::daemon_url::is_loopback(&url);
        let Some(health) = self.bank.health(&url).await.filter(|health| health.auth) else {
            return Outcome::Quiet;
        };
        // This computer's own token is never offered to another bank.
        let reached = loopback && self.local().reached(&url, &health);
        let foreign = |pair: &TokenFor| !reached && self.local().holds(pair.token());
        if let Some(pair) = &held
            && (foreign(pair) || self.ask(pair).await != Answer::Refused)
        {
            return Outcome::Quiet;
        }
        // What is now where its file was: the bank's folder has a login of the
        // same name since that app's moved there.
        let same = path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| self.store.folder(&address).join(name));
        let mut file = None;
        if let Some(same) = same
            && let Some(pair) = self.login_in(&url, &same)
            && !foreign(&pair)
            && self.ask(&pair).await == Answer::Accepted
        {
            file = Some(same);
        } else if loopback
            && self.local().is(&url, &health)
            && let Ok(Some(token)) = self.local().token(app_name(App::Update))
            && self.ask(&bank_store::given(&url, &token)).await == Answer::Accepted
        {
            let stored = self
                .store
                .put(&address, App::Update, &token, Reason::SamePair);
            file = stored.ok();
        }
        let file = file.as_deref().and_then(Path::to_str);
        Outcome::Left(format!(
            "The scheduled update: it has no login that the bank at {address} accepts, so it installs nothing. Its task was not changed. This makes the task new, and what you changed in it is lost; run it in a new PowerShell window: {}",
            task_again(
                &url,
                file.unwrap_or("<private token file>"),
                task.time.as_deref()
            )
        ))
    }

    /// The login for `url` in a token file. One with a mark of its encoding in
    /// front is none: a client would send that along.
    fn login_in(&self, url: &str, file: &Path) -> Option<TokenFor> {
        bank_store::open(url, file)
            .ok()
            .flatten()
            .filter(|pair| !pair.token().starts_with('\u{feff}'))
    }

    /// The entry does not settle by itself which bank and which login the app
    /// uses. Then nothing is sent and nothing changes. One line says so, unless
    /// the token file is the user's own, which stays where it is anyway.
    async fn unsure(
        &self,
        place: &Place,
        entry: &Entry,
        address: &Address,
        whose: Whose,
    ) -> Option<Outcome> {
        let who = who(place);
        let implied = entry.implied();
        let left = |why: String| {
            if whose == Whose::User && !implied {
                return Some(Outcome::Quiet);
            }
            Some(Outcome::Left(format!("{who}: {why}")))
        };
        if entry.hand_made() {
            return left(
                "it is not exactly what `pseudolife-mcp update --schedule` writes, so it was not changed. Nothing to do if it reaches your bank".into(),
            );
        }
        let Place::CodexRegistration(home) = place else {
            return None;
        };
        let told = match (self.codex_says)(home, implied).await {
            Ok(told) => told,
            // Another configuration can set the address, whatever the entry
            // names, so without an answer nobody is asked with its login.
            Err(why) => return left(format!("its settings were not changed: {why}")),
        };
        if let Some(why) = told.undecided(entry) {
            return left(format!(
                "{why}, so nothing was changed. Nothing to do if Codex reaches your bank"
            ));
        }
        let why = told.another_bank(address).filter(|_| implied)?;
        left(format!(
            "its entry names no address, and {why}, so nothing was changed. Nothing to do if Codex reaches your bank"
        ))
    }

    /// The app's login in the folder of its bank, for an entry whose own file
    /// is for another address. Without one there nobody is asked. A bank that
    /// does not answer can still accept it, so the next run looks again.
    async fn instead(
        &self,
        place: &Place,
        entry: &Entry,
        url: &str,
        address: &Address,
        places: &[Place],
    ) -> Option<Outcome> {
        self.store.find(address, place.app()).ok()??;
        let loopback = crate::daemon_url::is_loopback(url);
        if loopback {
            self.local();
        }
        let who = who(place);
        let silent = || {
            Outcome::Later(format!(
                "{who}: its token file is not for the bank at {address}, so nothing is sent. A login for that bank is kept here, but the bank did not say whether it accepts it. The next update tries again"
            ))
        };
        let Some(health) = self.bank.health(url).await else {
            return Some(silent());
        };
        if !health.auth {
            return None;
        }
        let turn = Turn {
            place,
            entry,
            app: place.app(),
            who: &who,
            url,
            address,
            // The one the entry names, not the one that was found.
            path: Path::new(entry.file.text()?),
            health: &health,
            reached: loopback && self.local().reached(url, &health),
        };
        match self.in_folder(&turn, places).await {
            (Fit::Free(_), Some(pair)) => Some(self.join(&turn, &pair).await),
            (Fit::Silent, _) => Some(silent()),
            _ => None,
        }
    }

    /// The login that lies in the bank's folder for the app already, and
    /// whether this entry may have it. Another place of the app can name it,
    /// and an open session can work with it, so it is never replaced while
    /// the bank accepts it.
    async fn in_folder(&self, turn: &Turn<'_>, places: &[Place]) -> (Fit, Option<TokenFor>) {
        let found = self.store.find(turn.address, turn.app).ok().flatten();
        let Some((file, pair)) = found.and_then(|file| {
            let pair = bank_store::open(turn.url, &file).ok()??;
            Some((file, pair))
        }) else {
            return (Fit::Refused, None);
        };
        if file == turn.path || (!turn.reached && self.local().holds(pair.token())) {
            return (Fit::Refused, None);
        }
        let used = self.names(turn.app, &file, Some(turn.place), places).await;
        let fit = self.may_have(turn.app, &pair, used, places).await;
        (fit, Some(pair))
    }

    /// Name the login in the bank's folder in this entry too.
    async fn join(&self, turn: &Turn<'_>, pair: &TokenFor) -> Outcome {
        let Turn { who, address, .. } = turn;
        // The line of the app's first place there says it already.
        let said = (who.to_string(), (*address).clone());
        let said = self.settled.borrow().contains(&said);
        self.put(turn, pair, Reason::SamePair)
            .await
            .unwrap_or_else(|| {
                if said {
                    return Outcome::Quiet;
                }
                Outcome::Changed(format!(
                    "{who}: it has its login for {address} back, the one in the folder of that bank{}",
                    restart(turn.app)
                ))
            })
    }

    /// What an installer does with the login `app` has in the folder of this
    /// computer's own bank, before it writes the app's entry.
    pub(in crate::cli) async fn standing(
        &self,
        app: App,
        file: &Path,
        pair: &TokenFor,
        places: &[Place],
    ) -> Standing {
        let used = self.names(app, file, None, places).await;
        match self.may_have(app, pair, used, places).await {
            // Without an answer nothing is known against it.
            Fit::Free(_) | Fit::Silent => Standing::Keep,
            Fit::Refused => Standing::Replace,
            Fit::Taken | Fit::Used(_) | Fit::Theirs(_) => Standing::Beside,
        }
    }

    /// Whether another place of `app` names this token file.
    async fn names(&self, app: App, file: &Path, but: Option<&Place>, places: &[Place]) -> bool {
        for place in places {
            if place.app() == app
                && Some(place) != but
                && !shared(place)
                && let Found::Entry(entry) = place.read().await
                && let Some(named) = entry.file.text().filter(|named| !named.is_empty())
                && full_path_named(named)
                    .is_some_and(|named| crate::runtime::same_path(&named, file))
            {
                return true;
            }
        }
        false
    }

    /// The token this computer's own bank has for the app.
    /// `folder` is what became of the login in the bank's folder.
    async fn renew(&self, turn: &Turn<'_>, refused: Option<&TokenFor>, folder: &Fit) -> Outcome {
        let Turn {
            who, url, address, ..
        } = turn;
        let left = |why: &str| {
            Outcome::Left(format!(
                "{who}: this computer's bank at {address} does not accept its login, and {why}. {}",
                pair_again(turn.app, url)
            ))
        };
        let token = match self.local().token(app_name(turn.app)) {
            Err(why) => return left(&why),
            Ok(None) => return left("its settings name no token for this app"),
            Ok(Some(token)) => token,
        };
        let pair = bank_store::given(url, &token);
        if refused.is_some_and(|refused| refused.token() == token)
            || self.ask(&pair).await != Answer::Accepted
        {
            return left("the token in the bank's own settings is not accepted either");
        }
        // One that the bank accepts stays, and this one gets a name beside it.
        let reason = if *folder == Fit::Refused {
            Reason::OwnBank
        } else {
            Reason::SamePair
        };
        self.put(turn, &pair, reason).await.unwrap_or_else(|| {
            Outcome::Changed(format!(
                "{who}: it has the present login of this computer's bank at {address}{}",
                restart(turn.app)
            ))
        })
    }

    /// An earlier token of the app that its own bank still accepts, from the
    /// copies that were kept beside its token file.
    async fn give_back(
        &self,
        turn: &Turn<'_>,
        refused: Option<&TokenFor>,
        foreign: bool,
        places: &[Place],
        folder: Fit,
    ) -> Outcome {
        let Turn {
            who, url, address, ..
        } = turn;
        let again = pair_again(turn.app, url);
        let left = Outcome::Left(if foreign {
            format!(
                "{who}: its login is not one for the bank at {address}, so it was not changed. Nothing to do if it reaches its bank. Otherwise it needs a new login. {again}"
            )
        } else {
            format!("{who}: the bank at {address} does not accept its login. {again}")
        });
        // Without Docker's answer a copy could be this computer's own token.
        if *self.local() == Local::Unknown {
            return Outcome::Left(format!(
                "{who}: the bank at {address} does not accept its login, and Docker did not say whether this computer has a bank of its own. Start Docker and run the update again, or give it a new login. {again}"
            ));
        }
        let mut tried: Vec<TokenFor> = refused.into_iter().cloned().collect();
        let mut kept = folder;
        for copy in kept_copies(turn.path) {
            let Some(pair) = bank_store::open(url, &copy).ok().flatten() else {
                continue;
            };
            if tried.contains(&pair) || self.local().holds(pair.token()) {
                continue;
            }
            tried.push(pair.clone());
            let name = match self.may_have(turn.app, &pair, false, places).await {
                Fit::Free(name) => name,
                Fit::Silent => {
                    return Outcome::Later(format!(
                        "{who}: the bank at {address} stopped answering, so nothing was changed. The next update tries again"
                    ));
                }
                fit => {
                    // The line says why one that still works stays away.
                    if !matches!(kept, Fit::Theirs(_) | Fit::Used(_)) {
                        kept = fit;
                    }
                    continue;
                }
            };
            return self
                .put(turn, &pair, Reason::KeptCopy)
                .await
                .unwrap_or_else(|| {
                    Outcome::Changed(format!(
                        "{who}: it has its earlier login for {address} back, as \"{name}\"{}",
                        restart(turn.app)
                    ))
                });
        }
        match kept {
            Fit::Used(other) => {
                let other = other.replacen("The ", "the ", 1);
                Outcome::Left(format!(
                    "{who}: the bank at {address} does not accept its login. An earlier one still works there, but {other} uses it now, so it was not put back. {again}"
                ))
            }
            Fit::Theirs(name) => Outcome::Left(format!(
                "{who}: the bank at {address} does not accept its login. An earlier one, \"{name}\", still works there. It is not put back by itself, because another app may have that name by now. {again}"
            )),
            _ => left,
        }
    }

    /// Whether an app may have this login of its own at its bank: the bank
    /// accepts it, and knows it by a name that is this app's. `invite` and
    /// `pair` also give names that are no app's, such as "laptop", and which
    /// app has one now cannot be told from the settings here: such a login
    /// stays with a place of the app that names it already (`used`).
    async fn may_have(&self, app: App, pair: &TokenFor, used: bool, places: &[Place]) -> Fit {
        match self.ask(pair).await {
            Answer::Refused => return Fit::Refused,
            Answer::Unclear => return Fit::Silent,
            Answer::Accepted => {}
        }
        if used {
            return Fit::Free(app_name(app).to_owned());
        }
        match self.bank.principal(pair).await {
            // With a single token every app is `default`.
            Some(name) if name == "default" => Fit::Free(name),
            // The bank has one token for a name (`principals`), so another app
            // works under this one only with the very same token.
            Some(name) if name == app_name(app) => {
                for place in places.iter().filter(|place| place.app() != app) {
                    if self.uses(place, pair.token()).await {
                        return Fit::Used(who(place));
                    }
                }
                Fit::Free(name)
            }
            Some(name) if !APP_NAMES.contains(&name.as_str()) => Fit::Theirs(name),
            Some(_) | None => Fit::Taken,
        }
    }

    /// Whether an entry holds this very token, itself or in the file it names,
    /// at whatever address. It is compared here and sent nowhere. What cannot
    /// be read does not count.
    async fn uses(&self, place: &Place, token: &str) -> bool {
        let Found::Entry(entry) = place.read().await else {
            return false;
        };
        let same = |held: String| {
            crate::board::identity::constant_time_equal(held.as_bytes(), token.as_bytes())
        };
        if entry.token().is_some_and(same) {
            return true;
        }
        // The app puts a variable's value in, so the file of the literal name
        // is not its file; and a path that comes with a repository can lead
        // off this computer.
        entry
            .file
            .text()
            .filter(|file| !shared(place) && !file.contains('$'))
            .and_then(full_path_named)
            .and_then(|path| crate::bank_login::token(&path))
            .is_some_and(same)
    }

    /// Who stands in the way when `place` gets a login in the folder of its
    /// bank: Claude Code's settings and Codex's registration hand theirs on.
    async fn held(&self, turn: &Turn<'_>) -> Option<HeldUp> {
        let Turn {
            place,
            entry,
            url,
            address,
            ..
        } = turn;
        if let Place::CodexRegistration(home) = place {
            let told = match (self.codex_says)(home, true).await {
                Ok(told) => told,
                Err(why) => return Some(HeldUp::Unread(why)),
            };
            if let Some(why) = told.undecided(entry) {
                return Some(HeldUp::Unread(why));
            }
            let another = told.another_bank(address).filter(|_| entry.implied());
            return match another {
                Some(why) => Some(HeldUp::Unread(why)),
                None => told.borrower(turn.path, address),
            };
        }
        if !is_settings(place) {
            return None;
        }
        let before = entry.named();
        let mut after = before.clone();
        let file = format!("{}.token", app_name(place.app()));
        let file = self.store.folder(address).join(file);
        after[0] = Some((*url).to_owned());
        after[1] = Some(file.display().to_string());
        (self.held_up)(&before, &after)
    }

    /// Store the token, then change the entry. `None` when both are done.
    async fn put(&self, turn: &Turn<'_>, pair: &TokenFor, reason: Reason) -> Option<Outcome> {
        let failed = |why: String| {
            Some(Outcome::Left(format!(
                "{}: its login stays where it is: {why}",
                turn.who
            )))
        };
        match self.held(turn).await {
            // Both work with it as before.
            Some(HeldUp::By { .. }) if turn.held().as_ref() == Some(pair) => {
                return Some(Outcome::Quiet);
            }
            Some(HeldUp::By { who, way_out }) => {
                return Some(Outcome::Left(format!(
                    "{}: the login in its settings does not work at the bank at {}. It was not changed, because {who} uses the same token file. {way_out}. Then run the update again",
                    turn.who, turn.address
                )));
            }
            Some(HeldUp::Unread(why)) => {
                return Some(Outcome::Left(format!("{}: {}", turn.who, unread(&why))));
            }
            None => {}
        }
        let file = match self.store.put(turn.address, turn.app, pair.token(), reason) {
            Ok(file) => file,
            Err(error) => return failed(error.to_string()),
        };
        if let Some(bank) = &turn.health.bank {
            // A hint for people and for later runs; it decides nothing.
            let _ = self.store.note_bank(turn.address, bank);
        }
        let Some(file) = file.to_str() else {
            return failed("the home folder's path is not Unicode".into());
        };
        let new = Pair {
            url: turn.url.to_owned(),
            file: file.to_owned(),
        };
        match turn.place.replace(turn.entry, &new).await {
            Ok(Replaced::Done { .. }) => {
                let place = (turn.who.to_owned(), turn.address.clone());
                self.settled.borrow_mut().push(place);
                None
            }
            Ok(Replaced::Changed) => Some(Outcome::Later(format!(
                "{}: its settings changed during this run, so they were left as they are. The next update looks again",
                turn.who
            ))),
            // It may have ended halfway: the text says what was kept.
            Err(why) => Some(Outcome::Left(format!(
                "{}: its settings were not changed as planned: {why}",
                turn.who
            ))),
        }
    }

    fn local(&self) -> &Local {
        self.local.get_or_init(self.find)
    }

    async fn ask(&self, pair: &TokenFor) -> Answer {
        let known = self
            .asked
            .borrow()
            .iter()
            .find(|(known, _)| known == pair)
            .map(|(_, answer)| *answer);
        if let Some(answer) = known {
            return answer;
        }
        let answer = self.bank.accepts(pair).await;
        self.asked.borrow_mut().push((pair.clone(), answer));
        answer
    }

    fn whose(&self, path: &Path) -> Whose {
        let Some(folder) = path.parent() else {
            return Whose::User;
        };
        if std::fs::symlink_metadata(folder.join(ADDRESS_FILE)).is_ok() {
            Whose::Bank
        } else if crate::runtime::same_path(folder, &self.earlier)
            || crate::runtime::same_path(folder, &self.codex)
        {
            Whose::Client
        } else {
            Whose::User
        }
    }
}

fn is_settings(place: &Place) -> bool {
    matches!(place, Place::Json(json) if json.part == json::Part::Settings)
}

/// Whether an app may have a login that was its own.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fit {
    /// Under this name.
    Free(String),
    /// The bank does not accept it, or there is none.
    Refused,
    /// The bank did not say whether it accepts it.
    Silent,
    /// It is another app's name, or the bank does not say the name.
    Taken,
    /// The entry of this other app holds the same one.
    Used(String),
    /// This name is no app's.
    Theirs(String),
}

/// What an installer does with a login in the folder of its bank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Standing {
    Keep,
    /// The bank refuses it.
    Replace,
    /// It stays for another app or session, and this app gets another file.
    Beside,
}

/// One entry on its way into the folder.
struct Turn<'a> {
    place: &'a Place,
    entry: &'a Entry,
    app: App,
    who: &'a str,
    url: &'a str,
    address: &'a Address,
    path: &'a Path,
    health: &'a Health,
    /// This computer's own bank answered.
    reached: bool,
}

impl Turn<'_> {
    /// The login the entry has now.
    fn held(&self) -> Option<TokenFor> {
        bank_store::open(self.url, self.path).ok().flatten()
    }
}

/// Why the settings stay when nobody can say who else uses them.
fn unread(why: &str) -> String {
    format!("the login in its settings stays where it is, because {why}")
}

/// The entry comes with a project's repository, not from this user.
fn shared(place: &Place) -> bool {
    matches!(place, Place::Json(json) if matches!(json.part, json::Part::Shared(_)))
}

fn who(place: &Place) -> String {
    match place {
        Place::Json(json::Place {
            app,
            part: json::Part::Project(folder) | json::Part::Shared(folder),
            ..
        }) => format!("{} (project {folder})", label(*app)),
        _ => label(place.app()).to_owned(),
    }
}

/// The scheme, host and port of an HTTP entry's address.
fn origin(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

/// The copies this client kept beside a token file it replaced, newest
/// first. Their names carry no time, so the file's own one counts.
fn kept_copies(path: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Vec::new();
    };
    let prefix = format!("{name}.bak-pseudolife-");
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
