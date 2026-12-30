//! Which login each app uses at the address `connect` brings it to.
//!
//! A stored login belongs to the address it was stored for. It goes to
//! another one only on the person's word that the bank is there now:
//! `--leaving` names the old address, or they say yes to the one question.
//! The fingerprint that `/health` shows decides whether there is something to
//! ask. It never answers: a bank restored from a backup shows the same one.
//!
//! For each app, the first that applies:
//! 1. the login this run was given (`--token-file`, `--code`);
//! 2. none, when the bank asks for none;
//! 3. the login an entry of the app already uses at this address;
//! 4. its own login that is stored for this address;
//! 5. its login at the old address, on the person's word;
//! 6. one that a pairing left there for this computer;
//! 7. nothing: the app stays where it is and is named.
//!
//! One that was stored and that the bank there refuses gives way to the next.
use super::{Cred, net, pyjson};
use crate::bank_address::Address;
use crate::bank_store::{self, App, BankStore, Reason, TokenFor};
use crate::cli::entries::folders::app_name;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What one entry holds: the address it names and its login.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Held {
    pub url: Option<String>,
    pub file: Option<String>,
    /// A token written into the entry, which counts only without a file.
    pub token: Option<String>,
}

/// It can hold a token.
impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("url", &self.url)
            .field("file", &self.file)
            .field("token", &self.token.as_ref().map(|_| ".."))
            .finish()
    }
}

impl Held {
    pub(super) fn new(url: Option<&str>, file: Option<&str>, token: Option<&str>) -> Self {
        let text = |text: Option<&str>| text.filter(|text| !text.is_empty()).map(str::to_owned);
        Self {
            url: text(url),
            file: text(file),
            token: text(token),
        }
    }

    pub(super) fn has_login(&self) -> bool {
        self.file.is_some() || self.token.is_some()
    }

    /// The app fills a variable in itself, so the entry is not `connect`'s.
    pub(super) fn has_variable(&self) -> bool {
        [&self.url, &self.file]
            .into_iter()
            .flatten()
            .any(|text| text.contains('$'))
    }

    /// The token file as a full path, `None` when the entry names it by a
    /// path that depends on the folder the app starts in.
    fn path(&self) -> Option<PathBuf> {
        crate::credentials::full_path_named(self.file.as_deref()?)
    }

    /// The token file as the entry names it, where that is no full path.
    pub(super) fn half_path(&self) -> Option<&str> {
        self.file.as_deref().filter(|_| self.path().is_none())
    }

    /// The address its login belongs to: the one beside the token file, else
    /// the one the entry names. An entry that names none may take one from
    /// anywhere, so it is not known.
    pub(super) fn belongs(&self) -> Option<Address> {
        if let Some(path) = self.path()
            && let Err(refusal) = bank_store::check(&path, "")
        {
            return refusal.stored;
        }
        Address::parse(self.url.as_deref()?).ok()
    }

    /// Its login, for the address it belongs to, or why it cannot be used.
    fn login(&self, belongs: &Address) -> Result<TokenFor, String> {
        let login = match (&self.file, &self.token) {
            (Some(file), _) => {
                let Some(path) = self.path() else {
                    return Err(format!("its token file {file} is not named by a full path"));
                };
                super::check_token_file(belongs.as_str(), &path.to_string_lossy())
                    .map_err(|why| format!("its token file {file} cannot be used ({why})"))?
            }
            (None, Some(token)) => {
                crate::credentials::decode_token(token.as_bytes())
                    .map_err(|_| "the token in its entry is not a well-formed one".to_owned())?;
                bank_store::given(belongs.as_str(), token)
            }
            (None, None) => return Err("its entry has no login".into()),
        };
        if login.token().is_empty() {
            return Err("its token file is empty".into());
        }
        if login.token().contains('\u{7f}') {
            return Err(
                "its token contains a DEL control character, so it cannot be sent".to_owned(),
            );
        }
        Ok(login)
    }
}

/// How another address of an app's login relates to the one typed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Relation {
    /// `--leaving` names it.
    Leaving,
    /// `--leaving` names it, and the two show different banks.
    LeavingOther,
    /// Both show the same bank; `answers` when the old one still does.
    Same {
        answers: bool,
    },
    Other,
    /// It cannot be told, and why.
    Unknown(String),
}

/// The person's word that the bank at this address is at the typed one now.
/// Made only from `--leaving` and from a yes to the question.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Word(Address);

impl Word {
    /// The login for the typed address: the one place where a stored token
    /// becomes one for another address.
    fn carry(&self, login: &TokenFor, target: &str) -> Option<TokenFor> {
        (Address::parse(login.url()).as_ref() == Ok(&self.0))
            .then(|| bank_store::given(target, login.token()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Choice {
    /// One of its entries is there already, with its login in this file.
    There(String),
    /// Stored for the typed address, the first to try first.
    Stored(Vec<PathBuf>),
    /// Its login at the old address, now for the typed one. Also a token that
    /// an entry holds itself for the typed one: it goes into a file.
    Along {
        from: Address,
        login: TokenFor,
        shown: Cred,
    },
    /// The same, once the person says so.
    Ask { from: Address },
    /// It has none for the typed address, and why.
    Left { from: Option<Address>, why: String },
    /// `--only-leaving`, and it is at none of those addresses.
    Apart,
}

/// A login of an app that was checked at the typed address.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tried {
    /// The one stored in this file.
    File(PathBuf),
    /// The one its entries have for this address.
    From(Address),
}

/// A login as it is checked at the typed address.
pub(super) struct Pair {
    pub login: TokenFor,
    /// What a message calls it.
    pub shown: Cred,
    /// `shown` is a file that a client uses for this very address, so the
    /// check reads it as the client will. Otherwise only the login itself is
    /// used, never the place it came from.
    pub file: bool,
}

/// What an entry gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Use {
    /// Its login stays as it is.
    Keep,
    File(String),
    /// The bank asks for no login, so the entry names none.
    Nothing,
    /// The whole entry stays as it is.
    Stay,
}

/// The login this run was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Given {
    /// A file the user named.
    File(String),
    /// The one the pairing code brings, stored for each app.
    Pairing,
}

/// What `/health` at the typed address says.
#[derive(Clone, Debug, Default)]
pub(super) struct Bank {
    /// It asks for a login.
    pub auth: bool,
    /// Its fingerprint, when it shows one.
    pub id: Option<String>,
    /// It takes nothing that is written.
    pub read_only: bool,
}

/// A login to store and why it is, or why there is none.
type Storable = Result<(TokenFor, Reason), String>;

pub(super) struct Logins {
    target: String,
    address: Option<Address>,
    given: Option<Given>,
    leaving: Vec<Address>,
    /// Only what is at an address in `leaving` changes.
    only: bool,
    store: Option<BankStore>,
    bank: Bank,
    looked: bool,
    relations: BTreeMap<String, Relation>,
    yes: Vec<Address>,
    held: Vec<(&'static str, Held)>,
    /// Why an app would send a login to a bank that asks for none.
    inherited: BTreeMap<&'static str, String>,
    /// Why an app stays whatever its login is, with the step that ends it.
    held_up: BTreeMap<&'static str, String>,
    choices: BTreeMap<&'static str, Choice>,
    /// What the bank there refused of an app.
    spent: Vec<(&'static str, Tried)>,
    /// The login that this run's code brought, and its file: it is for what
    /// the run is for, and for nothing that looks for one.
    brought: Option<(String, TokenFor)>,
    /// The logins to store, each as it was checked, or why there is none.
    ready: Vec<(&'static str, Storable)>,
    /// The files that hold the logins now, once they are stored.
    files: BTreeMap<&'static str, String>,
}

/// The program a login is stored for.
pub(super) fn app(client: &str) -> App {
    match client {
        "antigravity" => App::Antigravity,
        "claude-code" => App::ClaudeCode,
        "claude-desktop" => App::ClaudeDesktop,
        "codex" => App::Codex,
        "gemini" => App::Gemini,
        _ => App::Update,
    }
}

/// A bank's fingerprint as `/health` gives it.
pub(super) fn fingerprint(health: &pyjson::Dict) -> Option<String> {
    pyjson::get(health, "bank")
        .and_then(pyjson::J::as_str)
        .filter(|id| id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
}

/// Addresses as a sentence names them.
fn listed(addresses: &[Address]) -> String {
    match addresses {
        [] => String::new(),
        [one] => one.to_string(),
        [first @ .., last] => format!(
            "{} and {last}",
            first
                .iter()
                .map(Address::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// An address as an argument; brackets are a pattern to some shells.
pub(in crate::cli) fn argument(url: &str) -> String {
    if url.contains('[') {
        format!("\"{url}\"")
    } else {
        url.to_owned()
    }
}

/// The command for the apps of a bank that was at `old` and is at `new` now.
/// It works as it stands, and an app of another bank stays there.
pub(in crate::cli) fn moving(new: &str, old: Option<&str>) -> String {
    let leaving = old.map_or_else(String::new, |old| format!(" --leaving {}", argument(old)));
    format!(
        "pseudolife-mcp connect {}{leaving} --only-leaving --yes",
        argument(new)
    )
}

impl Logins {
    pub(super) fn new(target: &str, given: Option<Given>, leaving: Vec<Address>) -> Self {
        Self {
            target: target.to_owned(),
            address: Address::parse(target).ok(),
            given,
            leaving,
            only: false,
            store: BankStore::for_user().ok(),
            bank: Bank {
                auth: true,
                id: None,
                read_only: false,
            },
            looked: false,
            relations: BTreeMap::new(),
            yes: Vec::new(),
            held: Vec::new(),
            inherited: BTreeMap::new(),
            held_up: BTreeMap::new(),
            choices: BTreeMap::new(),
            spent: Vec::new(),
            brought: None,
            ready: Vec::new(),
            files: BTreeMap::new(),
        }
    }

    /// `only`: `--only-leaving`.
    pub(super) fn limited(mut self, only: bool) -> Self {
        self.only = only;
        self
    }

    /// Whether there is something to decide, so that the plan of `rows` can
    /// change once the bank was asked.
    pub(super) fn decides(&self, rows: &[super::discover::Row]) -> bool {
        self.given.is_none()
            || self.only
            || rows
                .iter()
                .any(|row| self.given_for(row.client).is_none() && row.held.is_some())
    }

    /// The folders of a test, not of the user who runs it.
    #[cfg(test)]
    pub(super) fn with_store(mut self, store: BankStore) -> Self {
        self.store = Some(store);
        self
    }

    /// The login of this run, where `client` gets it. What the run is not for
    /// keeps everything, and so does a scheduled update that has no use for it.
    pub(super) fn given_for(&self, client: &str) -> Option<&Given> {
        self.given
            .as_ref()
            .filter(|_| !match self.choices.get(client) {
                Some(Choice::Apart) => true,
                Some(Choice::Left { .. }) => client == super::SCHEDULE,
                _ => false,
            })
    }

    /// Whether the board, of which [`net::board_line`] says `line`, lets a
    /// program write: else what it is instead.
    pub(super) fn board_for_writes(&self, line: &str) -> Result<(), String> {
        if self.bank.read_only {
            return Err("read-only".to_owned());
        }
        if net::board_lets_in(line) {
            return Ok(());
        }
        Err(line.to_owned())
    }

    /// The scheduled update needs the board, and `board` says why the login that
    /// it would get cannot use it: another one that is stored for it is next,
    /// else it keeps what it has.
    pub(super) fn not_let_in(&mut self, board: &str) {
        if self.given_for(super::SCHEDULE).is_none() && self.refused(super::SCHEDULE) {
            return;
        }
        let why = format!(
            "the scheduled update needs the agent board, and with this login the one at {} is {board}",
            self.target
        );
        self.leave(super::SCHEDULE, why);
    }

    /// Whether `--only-leaving` keeps this run away from `held`.
    pub(super) fn is_apart(&self, held: &Held) -> bool {
        self.only
            && match &held.url {
                Some(url) => Address::parse(url).ok().is_none_or(|address| {
                    Some(&address) != self.address.as_ref() && !self.leaving.contains(&address)
                }),
                None => held.has_login(),
            }
    }

    /// The token file a command for an app that is not registered names.
    pub(super) fn file_to_name(&self) -> Option<&str> {
        match &self.given {
            Some(Given::File(file)) => Some(file),
            _ => None,
        }
    }

    /// Whether `client` gets the login of a code that is not used yet, so that
    /// no file holds it.
    pub(super) fn gets_new_login(&self, client: &str) -> bool {
        self.given_for(client) == Some(&Given::Pairing)
    }

    /// Whether `held`, a file that `client` names for the typed address, holds
    /// the login that lies in `file`. The login of a code is in neither, and
    /// half a path names no file here.
    pub(super) fn same(&self, client: &str, held: &str, file: &str) -> bool {
        !self.gets_new_login(client)
            && Path::new(held).is_absolute()
            && crate::bank_login::same(&self.target, held, file)
    }

    /// Where a login for the typed address is stored for `client`.
    fn stored_as(&self, client: &str) -> Option<String> {
        let folder = self.store.as_ref()?.folder(self.address.as_ref()?);
        folder
            .join(format!("{}.token", app_name(app(client))))
            .to_str()
            .map(str::to_owned)
    }

    /// Decide for every app that has an entry to write: `entries` are those
    /// entries, in the order of the plan. A run that was given the login has
    /// nothing to decide. `inherited` says of an app why it would send a login
    /// that its entry does not name, and `held_up` why its entry cannot change.
    pub(super) async fn look(
        &mut self,
        bank: Bank,
        entries: Vec<(&'static str, Held)>,
        inherited: BTreeMap<&'static str, String>,
        held_up: BTreeMap<&'static str, String>,
    ) {
        self.bank = bank;
        self.held = entries;
        self.inherited = inherited;
        self.held_up = held_up;
        self.looked = true;
        self.choose();
        let mut elsewhere: Vec<Address> = Vec::new();
        for (client, held) in &self.held {
            let Some(address) = held.belongs() else {
                continue;
            };
            // The login that an app has for the typed address may not be
            // enough: another bank can have been there before.
            let wanted = match self.choices.get(client) {
                Some(Choice::Left { .. }) => true,
                _ => self.leaving.contains(&address),
            };
            if wanted && Some(&address) != self.address.as_ref() && !elsewhere.contains(&address) {
                elsewhere.push(address);
            }
        }
        for address in elsewhere {
            let relation = self.relate(&address).await;
            self.relations.insert(address.to_string(), relation);
        }
        self.choose();
    }

    /// Compare the bank at `old` with the one at the typed address. Nothing
    /// but `/health` is asked, without a login.
    async fn relate(&self, old: &Address) -> Relation {
        let leaving = self.leaving.contains(old);
        let mut answers = false;
        let mut known: Vec<String> = Vec::new();
        if self.bank.id.is_some() {
            if let Ok(Some(health)) = net::probe_health(old.as_str()).await
                && let Some(health) = health.as_dict()
            {
                answers = pyjson::get(health, "status").and_then(pyjson::J::as_str) == Some("ok");
                known.extend(fingerprint(health));
            }
            // What was noted there counts while nobody answers: another bank
            // can have taken the address since.
            if known.is_empty() {
                known.extend(self.store.as_ref().and_then(|store| store.bank(old)));
            }
        }
        match &self.bank.id {
            Some(id) if known.contains(id) && leaving => Relation::Leaving,
            Some(id) if known.contains(id) => Relation::Same { answers },
            Some(_) if !known.is_empty() && leaving => Relation::LeavingOther,
            Some(_) if !known.is_empty() => Relation::Other,
            _ if leaving => Relation::Leaving,
            None => Relation::Unknown(format!("{} does not say which bank it is", self.target)),
            Some(_) if answers => Relation::Unknown(format!("{old} does not say which bank it is")),
            Some(_) => Relation::Unknown(format!("{old} does not answer")),
        }
    }

    /// The entry is at the typed address, and names no login or one for it.
    pub(super) fn is_there(&self, held: &Held) -> bool {
        let named = held.url.as_deref().and_then(|url| Address::parse(url).ok());
        named.is_some()
            && named == self.address
            && (!held.has_login() || held.belongs() == self.address)
    }

    fn choose(&mut self) {
        for (client, why) in self.held_up.clone() {
            if !self.entries_of(client).is_empty() {
                self.leave(client, why);
            }
        }
        if !self.bank.auth {
            // No login goes along, so none may come from somewhere else.
            for (client, why) in std::mem::take(&mut self.inherited) {
                if self.given_for(client).is_none()
                    && !self.held_up.contains_key(client)
                    && let Some(held) = self
                        .entries_of(client)
                        .iter()
                        .find(|held| !self.is_there(held))
                {
                    let from = held.belongs();
                    self.choices.insert(client, Choice::Left { from, why });
                }
            }
            return;
        }
        let mut clients: Vec<&'static str> = Vec::new();
        for (client, _) in &self.held {
            if !clients.contains(client) {
                clients.push(client);
            }
        }
        for client in clients {
            let held = self.entries_of(client);
            // An entry without an address does not say that it was there.
            let named = |held: &Held| {
                let address = held.url.as_deref().and_then(|url| Address::parse(url).ok());
                address.is_some()
            };
            if self.only && !held.iter().any(named) {
                self.choices.insert(client, Choice::Apart);
                continue;
            }
            if self.given_for(client).is_some() || self.held_up.contains_key(client) {
                continue;
            }
            let choice = self.choice(client, &held);
            self.choices.insert(client, choice);
        }
    }

    fn choice(&self, client: &str, entries: &[Held]) -> Choice {
        let refused = |from: &Address| self.is_spent(client, &Tried::From(from.clone()));
        let there = |held: &&Held| {
            held.has_login()
                && held.belongs().is_some_and(|belongs| {
                    Some(&belongs) == self.address.as_ref()
                        && held.login(&belongs).is_ok()
                        && !refused(&belongs)
                })
        };
        let there: Vec<&Held> = entries.iter().filter(there).collect();
        if let Some(file) = there.iter().find_map(|held| held.file.clone()) {
            return Choice::There(file);
        }
        // A token in an entry goes into a file, which every entry can name.
        if let Some(from) = &self.address
            && let Some(login) = there.iter().find_map(|held| held.login(from).ok())
        {
            return Choice::Along {
                from: from.clone(),
                shown: Cred::Literal(login.token().to_owned()),
                login,
            };
        }
        let (own, paired) = match self.stored(client) {
            Ok(files) => files,
            Err(why) => return Choice::Left { from: None, why },
        };
        if !own.is_empty() {
            return Choice::Stored(own);
        }
        let mut ask = None;
        let mut left = None;
        for held in entries {
            let Some(belongs) = held.belongs() else {
                if held.has_login() {
                    left.get_or_insert(Choice::Left {
                        from: None,
                        why: "its entry does not say which bank its login is for".to_owned(),
                    });
                }
                continue;
            };
            if refused(&belongs) {
                continue;
            }
            let stay = |why: String| Choice::Left {
                from: Some(belongs.clone()),
                why,
            };
            // A file the app lost can still be stored for that address.
            let spare = || {
                let file = self
                    .store
                    .as_ref()?
                    .find(&belongs, app(client))
                    .ok()
                    .flatten()?;
                let login = super::check_token_file(belongs.as_str(), file.to_str()?).ok()?;
                Some((login, Cred::File(file.to_str()?.to_owned())))
            };
            let own = held.login(&belongs).map(|login| {
                let shown = match &held.file {
                    Some(file) => Cred::File(file.clone()),
                    None => Cred::Literal(login.token().to_owned()),
                };
                (login, shown)
            });
            let (login, shown) = match own.or_else(|why| spare().ok_or(why)) {
                Ok(own) => own,
                Err(why) => {
                    left.get_or_insert(stay(why));
                    continue;
                }
            };
            if Some(&belongs) == self.address.as_ref() {
                continue;
            }
            let said = match self.relations.get(belongs.as_str()) {
                Some(Relation::Leaving) => true,
                Some(Relation::Same { .. } | Relation::LeavingOther) => self.yes.contains(&belongs),
                Some(Relation::Other) => {
                    left.get_or_insert(stay(format!(
                        "{} is another bank than {belongs}, and no login for it is stored here",
                        self.target
                    )));
                    continue;
                }
                Some(Relation::Unknown(why)) => {
                    left.get_or_insert(stay(format!(
                        "no login for {} is stored here, and {why}",
                        self.target
                    )));
                    continue;
                }
                None => {
                    left.get_or_insert(stay(String::new()));
                    continue;
                }
            };
            if !said {
                ask.get_or_insert(Choice::Ask { from: belongs });
                continue;
            }
            if let Some(login) = Word(belongs.clone()).carry(&login, &self.target) {
                return Choice::Along {
                    from: belongs,
                    login,
                    shown,
                };
            }
        }
        if !paired.is_empty() {
            return Choice::Stored(paired);
        }
        ask.or(left).unwrap_or_else(|| Choice::Left {
            from: None,
            why: "its entry has no login".to_owned(),
        })
    }

    fn is_spent(&self, client: &str, tried: &Tried) -> bool {
        self.spent
            .iter()
            .any(|(of, spent)| *of == client && spent == tried)
    }

    /// The files with a login for the typed address that `client` can use:
    /// its own, and those that a pairing left there for this computer.
    fn stored(&self, client: &str) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
        let (Some(store), Some(address)) = (&self.store, &self.address) else {
            return Ok((Vec::new(), Vec::new()));
        };
        // It also sees that the folder is the store's own and names the address.
        let first = store
            .find(address, app(client))
            .map_err(|error| error.to_string())?;
        let own = app_name(app(client));
        let mut named = Vec::new();
        let mut unnamed = Vec::new();
        for entry in std::fs::read_dir(store.folder(address))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".token")) else {
                continue;
            };
            let path = entry.path();
            if first.as_ref() == Some(&path) {
                continue;
            }
            if named_for(stem, own) {
                named.push(path);
            } else if !APPS.iter().any(|app| named_for(stem, app_name(*app))) {
                unnamed.push((entry.metadata().and_then(|meta| meta.modified()).ok(), path));
            }
        }
        named.sort();
        // The newest pairing first.
        unnamed.sort_by(|a, b| b.cmp(a));
        let usable = |path: &PathBuf| self.is_usable(client, path);
        Ok((
            first.into_iter().chain(named).filter(usable).collect(),
            unnamed
                .into_iter()
                .map(|(_, path)| path)
                .filter(usable)
                .collect(),
        ))
    }

    /// This run's code brought `login`, which lies in `file`.
    pub(super) fn brought(&mut self, file: &str, login: TokenFor) {
        self.brought = Some((file.to_owned(), login));
    }

    /// The login of this run's code, and its file.
    pub(super) fn paired(&self) -> Option<&(String, TokenFor)> {
        self.brought.as_ref()
    }

    fn is_usable(&self, client: &str, path: &Path) -> bool {
        !self.is_spent(client, &Tried::File(path.to_owned()))
            && super::check_token_file(&self.target, &path.to_string_lossy())
                .is_ok_and(|login| !login.token().is_empty())
    }

    /// The apps that this run gives one login together, which a pairing left
    /// in the bank's folder.
    pub(super) fn sharing(&self) -> Vec<&'static str> {
        self.apps()
            .filter(|client| self.paired_file(client).is_some())
            .collect()
    }

    /// The file of a pairing whose login `client` gets.
    fn paired_file(&self, client: &str) -> Option<&Path> {
        match self.choices.get(client) {
            Some(Choice::Stored(files)) => files
                .first()
                .filter(|file| !is_named_for(file, app_name(app(client))))
                .map(PathBuf::as_path),
            _ => None,
        }
    }

    /// What an entry of `client` that holds `held` gets.
    pub(super) fn of(&self, client: &str, held: &Held) -> Use {
        let file = |file: Option<String>| file.map_or(Use::Keep, Use::File);
        let here = |held: &Held| {
            held.has_login()
                && held
                    .belongs()
                    .is_some_and(|belongs| Some(&belongs) == self.address.as_ref())
        };
        if self.is_apart(held) {
            return Use::Stay;
        }
        // Once the scheduled update is to stay, only another spelling of its
        // address is brought up to date.
        if client == super::SCHEDULE
            && matches!(self.choices.get(client), Some(Choice::Left { .. }))
            && !self.is_there(held)
        {
            return Use::Stay;
        }
        match self.given_for(client) {
            Some(Given::File(given)) => return Use::File(given.clone()),
            Some(Given::Pairing)
                if matches!(self.choices.get(client), Some(Choice::Left { .. })) =>
            {
                return Use::Stay;
            }
            Some(Given::Pairing) => {
                return file(
                    self.files
                        .get(client)
                        .cloned()
                        .or_else(|| self.stored_as(client)),
                );
            }
            None => {}
        }
        if !self.looked {
            return Use::Keep;
        }
        if !self.bank.auth {
            return if self.is_there(held) {
                Use::Keep
            } else if self.choices.contains_key(client) {
                Use::Stay
            } else {
                Use::Nothing
            };
        }
        let own = !held.has_login()
            || (!self
                .address
                .clone()
                .is_some_and(|address| self.is_spent(client, &Tried::From(address)))
                && here(held)
                && held.file.is_some()
                && self
                    .address
                    .as_ref()
                    .is_some_and(|address| held.login(address).is_ok()));
        let stays = if own { Use::Keep } else { Use::Stay };
        let named = |file: Option<String>| match file {
            Some(file) if !held.has_login() || !own => Use::File(file),
            _ => stays.clone(),
        };
        if let Some(stored) = self.files.get(client) {
            return named(Some(stored.clone()));
        }
        match self.choices.get(client) {
            // An entry without a login follows the app, and the app stays.
            Some(Choice::Left { .. } | Choice::Apart) if !here(held) => Use::Stay,
            None | Some(Choice::Left { .. } | Choice::Apart) => stays,
            Some(Choice::There(there)) => named(Some(there.clone())),
            Some(Choice::Stored(_)) => named(self.file_of(client)),
            // The plan shows what a yes to the question brings.
            Some(Choice::Along { .. } | Choice::Ask { .. }) => named(self.stored_as(client)),
        }
    }

    /// The file an app's entries name for a login that is stored: one that a
    /// pairing left there gets the app's own name first.
    fn file_of(&self, client: &str) -> Option<String> {
        let Some(Choice::Stored(files)) = self.choices.get(client) else {
            return None;
        };
        let first = files.first()?;
        if is_named_for(first, app_name(app(client))) {
            first.to_str().map(str::to_owned)
        } else {
            self.stored_as(client)
        }
    }

    /// The login of `client` that `credential`, as the plan names it, stands
    /// for. `Err` says why there is none that may go to the typed address.
    pub(super) fn pair(&self, client: &str, credential: &Cred) -> Result<Pair, (Cred, String)> {
        let refused = |why: String| (credential.clone(), why);
        let along = match self.choices.get(client) {
            Some(Choice::Along { login, shown, .. }) if self.given_for(client).is_none() => {
                Some((login, shown))
            }
            _ => None,
        };
        let open = |path: &str| {
            super::check_token_file(&self.target, path)
                .map(|login| Pair {
                    login,
                    shown: Cred::File(path.to_owned()),
                    file: true,
                })
                .map_err(refused)
        };
        let carried = |login: &TokenFor, shown: &Cred| Pair {
            login: login.clone(),
            shown: shown.clone(),
            file: false,
        };
        match credential {
            Cred::File(path) if self.given_for(client).is_some() || !self.bank.auth => open(path),
            Cred::File(path) => {
                if let Some((login, shown)) = along
                    && self.stored_as(client).as_ref() == Some(path)
                {
                    return Ok(carried(login, shown));
                }
                if let Some(Choice::Stored(files)) = self.choices.get(client)
                    && self.file_of(client).as_ref() == Some(path)
                    && let Some(file) = files.first().and_then(|file| file.to_str())
                {
                    return open(file);
                }
                // The file of an entry that is there already.
                if self.held.iter().any(|(of, held)| {
                    *of == client
                        && held.file.as_ref() == Some(path)
                        && held.belongs().as_ref() == self.address.as_ref()
                }) {
                    return open(path);
                }
                Err(refused(format!("it is not stored for {}", self.target)))
            }
            Cred::Literal(token) => {
                if crate::credentials::decode_token(token.as_bytes()).is_err() {
                    return Err(refused(String::new()));
                }
                // Written in an entry: it goes to the address of that entry,
                // or it is the one the person sent along.
                let there = self.held.iter().any(|(of, held)| {
                    *of == client
                        && held.file.is_none()
                        && held.token.as_ref() == Some(token)
                        && held.belongs().as_ref() == self.address.as_ref()
                });
                match along {
                    Some((login, shown)) if login.token() == token => Ok(carried(login, shown)),
                    _ if there => Ok(carried(&bank_store::given(&self.target, token), credential)),
                    _ => Err(refused(format!(
                        "that token is not stored for {}",
                        self.target
                    ))),
                }
            }
            Cred::None => Err(refused(String::new())),
        }
    }

    /// The bank refuses the login that `client` would use. True when there is
    /// another one to try.
    pub(super) fn refused(&mut self, client: &'static str) -> bool {
        // It was stored for a bank that is not there any more, or it is not
        // known at the bank that is there now. No choice is made of it again,
        // so this ends.
        let tried = match self.choices.get(client) {
            None => return false,
            Some(Choice::Stored(files)) => files.first().cloned().map(Tried::File),
            Some(Choice::Along { from, .. }) => Some(Tried::From(from.clone())),
            Some(Choice::There(_)) => self.address.clone().map(Tried::From),
            Some(_) => None,
        };
        let next = tried
            .filter(|tried| !self.is_spent(client, tried))
            .map(|tried| {
                self.spent.push((client, tried));
                self.choice(client, &self.entries_of(client))
            });
        if let Some(next @ (Choice::Stored(_) | Choice::There(_) | Choice::Along { .. })) = next {
            self.choices.insert(client, next);
            return true;
        }
        let why = format!("{} does not accept its login", self.target);
        self.leave(client, why);
        false
    }

    fn entries_of(&self, client: &str) -> Vec<Held> {
        self.held
            .iter()
            .filter(|(of, held)| *of == client && !self.is_apart(held))
            .map(|(_, held)| held.clone())
            .collect()
    }

    /// `client` stays as it is, because of `why`.
    pub(super) fn leave(&mut self, client: &'static str, why: String) {
        let from = self
            .held
            .iter()
            .filter(|(of, _)| *of == client)
            .find_map(|(_, held)| held.belongs());
        self.choices.insert(client, Choice::Left { from, why });
        self.ready.retain(|(of, _)| *of != client);
    }

    // -- the question -----------------------------------------------------

    /// The addresses the one question is about.
    fn asked(&self) -> Vec<Address> {
        let mut found: Vec<Address> = Vec::new();
        for choice in self.choices.values() {
            if let Choice::Ask { from } = choice
                && !found.contains(from)
            {
                found.push(from.clone());
            }
        }
        found
    }

    /// The apps with an entry that this run can write.
    pub(super) fn apps(&self) -> impl Iterator<Item = &'static str> {
        self.order()
            .into_iter()
            .filter(|client| super::CLIENTS.contains(client))
    }

    /// The apps the question is about.
    pub(super) fn in_question(&self) -> Vec<&'static str> {
        self.order()
            .into_iter()
            .filter(|client| matches!(self.choices.get(client), Some(Choice::Ask { .. })))
            .collect()
    }

    pub(super) fn must_ask(&self) -> bool {
        !self.asked().is_empty()
    }

    /// What there is to answer, for a run that nobody watches.
    pub(super) fn looks_the_same(&self) -> String {
        let same = format!(
            "{} looks like the same bank as {}",
            self.target,
            listed(&self.asked())
        );
        let asked = self.in_question();
        if self.apps().all(|client| asked.contains(&client)) {
            return format!("{same}.");
        }
        format!("{same}, for {}.", asked.join(", "))
    }

    /// The sentence before the question, and the question.
    pub(super) fn question(&self) -> (String, String) {
        let asked = self.asked();
        let at = |wanted: fn(&Relation) -> bool| -> Vec<Address> {
            asked
                .iter()
                .filter(|address| self.relations.get(address.as_str()).is_some_and(wanted))
                .cloned()
                .collect()
        };
        let other = at(|relation| *relation == Relation::LeavingOther);
        if !other.is_empty() {
            let old = listed(&other);
            return (
                format!(
                    "{} shows another bank than {old}. A login given to a bank it does not belong to is not a secret any more.",
                    self.target
                ),
                format!(
                    "Use the logins from {} there anyway? [y/N] ",
                    listed(&asked)
                ),
            );
        }
        let answering = at(|relation| *relation == Relation::Same { answers: true });
        let both = if answering.is_empty() {
            String::new()
        } else {
            format!(
                "{} still answers too: if {} is only a copy of that bank, say no.",
                listed(&answering),
                self.target
            )
        };
        (
            both,
            format!(
                "This looks like the same bank as {}. Use its logins here? [y/N] ",
                listed(&asked)
            ),
        )
    }

    /// The person said yes to [`Self::question`].
    pub(super) fn agreed(&mut self) {
        self.yes = self.asked();
        self.choose();
    }

    /// Nobody is there to ask: the apps in question stay, and why.
    pub(super) fn nobody_to_ask(&mut self) {
        let asked: Vec<(&'static str, Address)> = self
            .choices
            .iter()
            .filter_map(|(client, choice)| match choice {
                Choice::Ask { from } => Some((*client, from.clone())),
                _ => None,
            })
            .collect();
        for (client, address) in asked {
            let why = if self.relations.get(address.as_str()) == Some(&Relation::LeavingOther) {
                format!("{} shows another bank than {address}", self.target)
            } else {
                format!(
                    "{} looks like the same bank, and nobody said that it is",
                    self.target
                )
            };
            self.choices.insert(
                client,
                Choice::Left {
                    from: Some(address),
                    why,
                },
            );
        }
    }

    /// Whether the banks were asked, so that the login of each app is known.
    pub(super) fn looked(&self) -> bool {
        self.looked || self.given.is_some()
    }

    /// Whether the bank asks for a login.
    pub(super) fn needs_login(&self) -> bool {
        self.bank.auth
    }

    /// The apps that stay because they have no login there. The others need
    /// another step first, which their reason names.
    pub(super) fn left_without_login(&self) -> Vec<&'static str> {
        let left = self.left();
        left.into_iter()
            .map(|(client, _)| client)
            .filter(|client| self.bank.auth && !self.held_up.contains_key(client))
            .collect()
    }

    /// The `--leaving` arguments that answer the question.
    pub(super) fn leaving(&self) -> String {
        let mut all = self.leaving.clone();
        for address in self.yes.iter().cloned().chain(self.asked()) {
            if !all.contains(&address) {
                all.push(address);
            }
        }
        let only = if self.only { " --only-leaving" } else { "" };
        all.iter()
            .map(|address| format!(" --leaving {}", argument(address.as_str())))
            .chain([only.to_owned()])
            .collect()
    }

    /// The arguments that keep a further run to what this one was for.
    pub(super) fn only_from(&self) -> String {
        if self.only {
            self.leaving()
        } else {
            String::new()
        }
    }

    // -- what is said -------------------------------------------------------

    /// The apps that stay as they are, each with its reason. The scheduled
    /// update is no app: `beside` is for it.
    pub(super) fn left(&self) -> Vec<(&'static str, String)> {
        self.staying(|client| super::CLIENTS.contains(&client))
    }

    /// What is no app and stays as it is, each with its reason.
    pub(super) fn beside(&self) -> Vec<(&'static str, String)> {
        self.staying(|client| !super::CLIENTS.contains(&client))
    }

    fn staying(&self, wanted: fn(&str) -> bool) -> Vec<(&'static str, String)> {
        self.order()
            .into_iter()
            .filter(|client| wanted(client))
            .filter_map(|client| match self.choices.get(client) {
                Some(Choice::Left { from, why }) => Some((client, stays(from.as_ref(), why))),
                _ => None,
            })
            .collect()
    }

    /// Why the entry of `client` that holds `held` stays as it is, for its row
    /// in the plan.
    pub(super) fn reason(&self, client: &str, held: &Held) -> String {
        if self.is_apart(held) {
            return self.apart_reason(held);
        }
        match self.choices.get(client) {
            Some(Choice::Left { from, why }) => stays(from.as_ref(), why),
            _ => stays(
                None,
                "it changed after connect had looked at it; run connect again",
            ),
        }
    }

    fn apart_reason(&self, held: &Held) -> String {
        let from = held.url.as_deref().and_then(|url| Address::parse(url).ok());
        let why = if self.leaving.is_empty() {
            "no address that the bank had before is known".to_owned()
        } else {
            format!(
                "only what is at {} goes to {}",
                listed(&self.leaving),
                self.target
            )
        };
        stays(from.as_ref(), &why)
    }

    /// The addresses where an app stays because nobody said whether it is the
    /// same bank: `--leaving` would answer that.
    pub(super) fn unknown(&self) -> Vec<Address> {
        let mut found = Vec::new();
        for (client, choice) in &self.choices {
            if let Choice::Left {
                from: Some(from), ..
            } = choice
                && match self.relations.get(from.as_str()) {
                    Some(relation) => {
                        matches!(relation, Relation::Unknown(_) | Relation::Same { .. })
                    }
                    // Only a stored login was tried, not the one from there.
                    None => {
                        self.spent.iter().any(|(of, _)| of == client)
                            && Some(from) != self.address.as_ref()
                    }
                }
                && !found.contains(from)
            {
                found.push(from.clone());
            }
        }
        found
    }

    fn order(&self) -> Vec<&'static str> {
        let mut clients: Vec<&'static str> = Vec::new();
        for (client, _) in &self.held {
            if !clients.contains(client) {
                clients.push(client);
            }
        }
        clients
    }

    /// One line for each app: what this run does with it. Empty when the run
    /// was given the login, which the plan shows.
    pub(super) fn lines(&self) -> Vec<(&'static str, &'static str, String)> {
        if matches!(self.given, Some(Given::File(_))) || !self.looked {
            return Vec::new();
        }
        let target = &self.target;
        self.order()
            .into_iter()
            .map(|client| {
                if self.given_for(client).is_some() {
                    let text = format!("goes to {target} with the login from the pairing code");
                    return (client, "given", text);
                }
                let there = self
                    .held
                    .iter()
                    .filter(|(of, _)| *of == client)
                    .all(|(_, held)| {
                        held.url.as_deref().and_then(|url| Address::parse(url).ok())
                            == self.address
                    });
                let (kind, text) = match self.choices.get(client) {
                    None if there => ("there", format!("is at {target} already")),
                    None => ("none", format!("goes to {target}, which asks for no login")),
                    Some(Choice::There(_)) if there => {
                        ("there", format!("is at {target} already"))
                    }
                    Some(Choice::There(_) | Choice::Stored(_)) => (
                        "stored",
                        format!("goes to {target} with the login stored for it"),
                    ),
                    Some(Choice::Along { from, .. }) if Some(from) == self.address.as_ref() => (
                        "along",
                        format!("goes on at {target}: its token goes into a file of its own"),
                    ),
                    Some(Choice::Along { from, .. }) => (
                        "along",
                        format!("goes to {target} with its login from {from}"),
                    ),
                    Some(Choice::Ask { from }) => (
                        "ask",
                        format!(
                            "goes to {target} with its login from {from}, if you say that it is the same bank"
                        ),
                    ),
                    Some(Choice::Left { from, why }) => ("left", stays(from.as_ref(), why)),
                    Some(Choice::Apart) => (
                        "apart",
                        self.held
                            .iter()
                            .find(|(of, _)| *of == client)
                            .map_or_else(String::new, |(_, held)| self.apart_reason(held)),
                    ),
                };
                (client, kind, text)
            })
            .collect()
    }

    // -- the store ----------------------------------------------------------

    /// The login that [`Self::store`] stores for `client`, and why.
    fn to_store(&self, client: &'static str) -> Option<Storable> {
        match (self.given_for(client), self.choices.get(client)) {
            (Some(Given::Pairing), _) => {
                let (_, login) = self.paired()?;
                Some(Ok((login.clone(), Reason::Given)))
            }
            (_, Some(Choice::Along { from, login, .. })) => {
                let reason = if Some(from) == self.address.as_ref() {
                    Reason::SamePair
                } else {
                    Reason::Moved
                };
                Some(Ok((login.clone(), reason)))
            }
            // What a pairing left there for this computer.
            (_, Some(Choice::Stored(files)))
                if files.first().and_then(|file| file.to_str())
                    != self.file_of(client).as_deref() =>
            {
                let file = files[0].to_string_lossy();
                let login = super::check_token_file(&self.target, &file);
                Some(login.map(|login| (login, Reason::Given)))
            }
            _ => None,
        }
    }

    /// Read the logins that this run stores, once: what is checked is what
    /// [`Self::store`] stores.
    pub(super) fn read_logins(&mut self) {
        let ready = |client| Some((client, self.to_store(client)?));
        self.ready = self.order().into_iter().filter_map(ready).collect();
    }

    /// Store the logins that the entries will name, before any entry does. An
    /// app whose login cannot be stored stays as it is.
    pub(super) fn store(&mut self) {
        let (Some(store), Some(address)) = (self.store.clone(), self.address.clone()) else {
            return;
        };
        self.keep_for_the_way_back(&store, &address);
        for (client, found) in std::mem::take(&mut self.ready) {
            let (login, reason) = match found {
                Ok(found) => found,
                Err(why) => {
                    self.leave(client, why);
                    continue;
                }
            };
            match store.put(&address, app(client), login.token(), reason) {
                Ok(file) => {
                    let Some(file) = file.to_str().map(str::to_owned) else {
                        self.leave(client, "the home folder's path is not Unicode".into());
                        continue;
                    };
                    self.files.insert(client, file);
                }
                Err(error) => self.leave(client, error.to_string()),
            }
        }
        // A hint for a later run, where something is stored: it decides nothing.
        if let Some(id) = &self.bank.id
            && !self.files.is_empty()
        {
            let _ = store.note_bank(&address, id);
        }
    }

    /// Whether an entry of `client` can name `file` once the logins are stored:
    /// an entry of the app names it already, it was given, or it lies in the
    /// bank's folder, from before or from this run.
    pub(super) fn may_name(&self, client: &str, file: &str) -> bool {
        let given = matches!(self.given_for(client), Some(Given::File(given)) if given == file);
        let has = |(of, held): &(&str, Held)| *of == client && held.file.as_deref() == Some(file);
        let stored = match self.choices.get(client) {
            Some(Choice::Stored(files)) => files.first().is_some_and(|own| own == Path::new(file)),
            _ => false,
        };
        given
            || stored
            || self.files.get(client).is_some_and(|own| own == file)
            || self.held.iter().any(has)
    }

    pub(super) fn a_stored_file(&self) -> Option<String> {
        self.order()
            .into_iter()
            .find_map(|client| self.files.get(client).cloned())
    }

    /// The login that an entry gives up for another bank's stays stored for
    /// its own address, for the way back.
    fn keep_for_the_way_back(&self, store: &BankStore, target: &Address) {
        for (client, held) in &self.held {
            // One that goes along leaves nothing behind it.
            if matches!(self.choices.get(client), Some(Choice::Along { .. }))
                || !matches!(self.of(client, held), Use::File(_) | Use::Nothing)
            {
                continue;
            }
            if let Some(belongs) = held.belongs()
                && belongs != *target
                && let Ok(login) = held.login(&belongs)
            {
                // Without it the way back needs a new login, no more.
                let _ = store.put(&belongs, app(client), login.token(), Reason::SamePair);
            }
        }
    }
}

const APPS: [App; 6] = [
    App::Antigravity,
    App::ClaudeCode,
    App::ClaudeDesktop,
    App::Codex,
    App::Gemini,
    App::Update,
];

/// Whether the store names a file so for this app: `<app>`, `<app>-2` and on.
fn named_for(stem: &str, app: &str) -> bool {
    stem.strip_prefix(app).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn is_named_for(file: &Path, app: &str) -> bool {
    file.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| named_for(stem, app))
}

fn stays(from: Option<&Address>, why: &str) -> String {
    match from {
        Some(from) => format!("stays at {from}: {why}"),
        None => format!("stays as it is: {why}"),
    }
}
