//! Token files that Pseudolife stores for a bank.
//!
//! They lie in one folder for each address,
//! `~/.pseudolife-mcp/banks/<key>/<app>.token`, where `<key>` is
//! [`Address::key`]. The file [`ADDRESS_FILE`] beside them holds the address
//! in one line; it is written before the first token and never changed.
//! [`BANK_FILE`] may hold the bank's fingerprint, which is a hint and decides
//! nothing.
//!
//! [`check`] is the rule for everyone who is about to send a token from a
//! file: when [`ADDRESS_FILE`] lies beside it, it must hold exactly the
//! address in use, or nothing is sent. It looks at no path, so a link to the
//! folder, another spelling of its name or another home makes no difference.
//! A token file with nothing beside it is used as it always was.
//!
//! [`TokenFor`] is a token together with the address it may go to. The setup
//! commands' requests take one, and only this module makes one.
use crate::{
    bank_address::Address,
    board::state,
    credentials::{CredentialError, CredentialProvider, decode_token},
    setup::files,
};
use std::{
    collections::HashSet,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// Beside the tokens of one address: that address, in one line.
pub const ADDRESS_FILE: &str = "pseudolife-bank-address";
/// Beside the tokens of one address: the bank's fingerprint, when known.
pub const BANK_FILE: &str = "pseudolife-bank-id";

/// More than any address needs; a longer file is not one of ours.
const ADDRESS_LIMIT: u64 = 1024;
/// How long a write waits for another command that is changing the same
/// folder. Not measured: a write holds the lock for a few file operations.
const LOCK_PATIENCE: Duration = Duration::from_secs(10);

// -- the check ----------------------------------------------------------------

/// Why the token in `file` is not sent to the address in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The token file, as the reader is shown it.
    pub file: PathBuf,
    /// The address its folder names, or `None` when [`ADDRESS_FILE`] is
    /// damaged, or missing where it has to be.
    pub stored: Option<Address>,
    /// The address in use: canonical, or as it was given.
    pub wanted: String,
    comparable: bool,
}

impl Refusal {
    /// The short reason, where no address can be named.
    pub fn code(&self) -> CredentialError {
        if self.stored.is_some() {
            STORED_FOR_ANOTHER
        } else {
            ADDRESS_DAMAGED
        }
    }
}

pub(crate) const STORED_FOR_ANOTHER: CredentialError =
    CredentialError("the token file is stored for another address");
pub(crate) const ADDRESS_DAMAGED: CredentialError =
    CredentialError("the file that names the token's address is missing or damaged");

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (file, wanted) = (self.file.display(), &self.wanted);
        match &self.stored {
            Some(stored) => write!(
                f,
                "the token file {file} is stored for {stored}, and the address in use is {wanted}, so its token was not sent"
            )?,
            None => write!(
                f,
                "the file {ADDRESS_FILE} beside {file} is missing or damaged: it must name the address that token is stored for. The address in use is {wanted}, and the token was not sent"
            )?,
        }
        if !self.comparable {
            return write!(
                f,
                "; fix: give the daemon's address as http(s)://<host>:<port>, with no zone and no port 0."
            );
        }
        // Brackets are a pattern to some shells.
        let quote = if wanted.contains('[') { "\"" } else { "" };
        write!(
            f,
            "; fix: on the host of {wanted} run `pseudolife-mcp invite <name>`, then here `pseudolife-mcp connect {quote}{wanted}{quote} --read-code`."
        )
    }
}
impl std::error::Error for Refusal {}

/// Whether the token in `file` may go to `url`: refused when the file beside
/// it names another address or cannot be understood. This is for a message,
/// or for a token that is read elsewhere; the credential that reads the
/// token itself compares the two in one held folder ([`admit`]).
pub fn check(file: &Path, url: &str) -> Result<(), Refusal> {
    compare(address_file(file), file, url)
}

/// [`check`] for an address file that is opened already. A message calls the
/// token file `shown`.
fn compare(
    address_file: io::Result<Option<fs::File>>,
    shown: &Path,
    url: &str,
) -> Result<(), Refusal> {
    let stored = match address_file.map(|file| file.map(read_address)) {
        Ok(None) => return Ok(()),
        Ok(Some(stored)) => stored,
        Err(_) => None,
    };
    let wanted = Address::parse(url).ok();
    if stored.is_some() && stored == wanted {
        return Ok(());
    }
    Err(Refusal {
        file: shown.to_path_buf(),
        stored,
        comparable: wanted.is_some(),
        wanted: match wanted {
            Some(address) => address.to_string(),
            // Only an origin is shown: anything else could hold a password.
            None if crate::daemon_url::validate(url).is_ok() => url.to_owned(),
            None => "not an http(s) address".to_owned(),
        },
    })
}

/// [`compare`], with the refusal printed once on stderr and its short code
/// returned, as for a private path that is refused.
pub(crate) fn admit(
    address_file: io::Result<Option<fs::File>>,
    shown: &Path,
    url: &str,
) -> Result<(), CredentialError> {
    compare(address_file, shown, url).map_err(|refusal| {
        static REPORTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
        let line = refusal.to_string();
        if REPORTED
            .lock()
            .is_ok_and(|mut seen| seen.insert(line.clone()))
        {
            crate::stderrln!("pseudolife-mcp: {line}");
        }
        refusal.code()
    })
}

/// Whether a credential was refused by this check, not for its own sake.
pub(crate) fn refused(error: CredentialError) -> bool {
    [STORED_FOR_ANOTHER, ADDRESS_DAMAGED].contains(&error)
}

/// The file [`ADDRESS_FILE`] beside `file`, opened; `None` where there need
/// not be one ([`without_address`]), and an error for one that cannot be read
/// or is no regular file.
pub(crate) fn address_file(file: &Path) -> io::Result<Option<fs::File>> {
    match beside(file)? {
        None => without_address(file).map(|()| None),
        found => Ok(found),
    }
}

/// Nothing names an address for the token in `file`. That is usual for any
/// file but one in a folder of the store, `banks/<20 hexadecimal digits>`:
/// there the name comes before the token, so one that is gone was lost, and
/// nobody can say which bank the token is for.
pub(crate) fn without_address(file: &Path) -> io::Result<()> {
    // An empty parent is the working directory.
    let folder = match file.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let folder = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let name = |path: &Path| Some(path.file_name()?.to_str()?.to_owned());
    let stored = name(&folder).is_some_and(|key| {
        key.len() == 20 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }) && folder.parent().and_then(name).as_deref() == Some("banks");
    if stored {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(())
}

fn beside(file: &Path) -> io::Result<Option<fs::File>> {
    let folder = file.parent().unwrap_or_else(|| Path::new(""));
    match open_regular(&folder.join(ADDRESS_FILE)) {
        Ok(file) => Ok(Some(file)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        // Nothing in the folder can be looked at, the token file included:
        // opening that one says why. A token file that is only missing leaves
        // the address file as what it is, one that cannot be read.
        Err(_)
            if fs::symlink_metadata(file)
                .is_err_and(|error| error.kind() != io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn open_regular(path: &Path) -> io::Result<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    fs::File::open(path)
}

/// The address an [`ADDRESS_FILE`] holds: the canonical spelling and at most
/// one line end, which an editor may have written its own way.
fn read_address(file: fs::File) -> Option<Address> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(ADDRESS_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > ADDRESS_LIMIT {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    Address::parse(line)
        .ok()
        .filter(|address| address.as_str() == line)
}

/// What the plugin hooks take for a yes, on stdout with exit 0.
pub const HOOK_SAME: &str = "pseudolife-token-address: same";
/// What precedes the refusal that the hooks relay.
pub const HOOK_REFUSED: &str = "pseudolife-token-address: refused: ";

/// `pseudolife-mcp token-address-check <address> <token file> [<its name>]`,
/// hidden: a plugin hook asks it when the file beside the token does not
/// name the address in use letter for letter, so the comparison has one
/// implementation. A hook that reads from inside the folder gives the path
/// from there, and the file's name for the message. It never opens the token
/// file. Exit 0 with [`HOOK_SAME`] on stdout when the token may go there; 1
/// with [`HOOK_REFUSED`] and the refusal; 2 on bad usage.
pub fn hook_command(arguments: Vec<std::ffi::OsString>) -> u8 {
    let usage = || {
        crate::stderrln!(
            "usage: pseudolife-mcp token-address-check <address> <token file> [<its name>]"
        );
        2
    };
    let (url, file, shown) = match arguments.as_slice() {
        [url, file] => (url, file, file),
        [url, file, shown] => (url, file, shown),
        _ => return usage(),
    };
    let Some(url) = url
        .to_str()
        .filter(|url| crate::daemon_url::validate(url).is_ok())
    else {
        return usage();
    };
    match compare(address_file(Path::new(file)), Path::new(shown), url) {
        Ok(()) => {
            println!("{HOOK_SAME}");
            0
        }
        Err(refusal) => {
            println!("{HOOK_REFUSED}{refusal}");
            1
        }
    }
}

// -- a token and its address --------------------------------------------------

/// A token together with the one address it may be sent to. A request that
/// takes one sends the token to [`TokenFor::url`] and nowhere else.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenFor {
    url: String,
    token: String,
}

impl TokenFor {
    /// The address, spelled as the command was given it.
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for TokenFor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenFor")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// The pair for a token that is not in a file: typed, drawn for a pairing,
/// or read from a setting.
pub(crate) fn given(url: &str, token: &str) -> TokenFor {
    TokenFor {
        url: url.to_owned(),
        token: token.to_owned(),
    }
}

/// Why [`open`] made no pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// The token belongs to another address: the text names both and the fix.
    Elsewhere(Box<Refusal>),
    /// The file itself cannot be used.
    Unusable(CredentialError),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elsewhere(refusal) => refusal.fmt(f),
            Self::Unusable(error) => error.fmt(f),
        }
    }
}

/// The pair for the token in `file`, refused as [`check`] says. `None` for a
/// file without a token.
pub(crate) fn open(url: &str, file: &Path) -> Result<Option<TokenFor>, OpenError> {
    let provider = CredentialProvider::for_address(url, None, Some(file.to_path_buf()))
        .map_err(OpenError::Unusable)?;
    if let Some(refusal) = provider.address_refusal() {
        return Err(OpenError::Elsewhere(Box::new(refusal)));
    }
    let snapshot = provider.snapshot().map_err(OpenError::Unusable)?;
    Ok(snapshot.token().map(|token| given(url, token)))
}

// -- the folders --------------------------------------------------------------

/// The programs a token file is stored for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Antigravity,
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    Gemini,
    /// The scheduled update.
    Update,
}

impl App {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::ClaudeCode => "claude-code",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Update => "unattended-update",
        }
    }

    /// The file's name: `<app>.token`, then `<app>-2.token` and so on.
    fn file(self, number: usize) -> String {
        match number {
            1 => format!("{}.token", self.name()),
            _ => format!("{}-{number}.token", self.name()),
        }
    }
}

/// Why a token is stored for an address. Every [`BankStore::put`] names one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// This run was given it for this address: a pairing, a typed or pasted
    /// token, or a token file the user named.
    Given,
    /// This computer's own bank is at this address, and this is its token.
    OwnBank,
    /// The app's own entry names this address and this token already.
    SamePair,
    /// The bank is at this address now, and the token is the bank's.
    Moved,
    /// A copy the client kept of the app's token.
    KeptCopy,
}

impl Reason {
    /// Whether the token takes the place of another one the app has for the
    /// same address. The other reasons never replace a file with other
    /// content: that token can stand for another mailbox, so the new one
    /// gets a name of its own.
    fn replaces(self) -> bool {
        matches!(self, Self::Given | Self::OwnBank)
    }
}

/// Why the store could not do something. No text holds a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// The folder of `address` names another one.
    OtherAddress {
        folder: PathBuf,
        address: Address,
        named: Address,
    },
    /// The folder holds tokens, and [`ADDRESS_FILE`] is missing or damaged.
    Unnamed {
        folder: PathBuf,
        address: Address,
    },
    /// The folder is a link, or not a folder.
    NotAFolder {
        folder: PathBuf,
        address: Address,
    },
    Token(CredentialError),
    Write(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (folder, address) = match self {
            Self::OtherAddress {
                folder,
                address,
                named,
            } => {
                write!(
                    f,
                    "the folder {} should hold the tokens for {address}, but its {ADDRESS_FILE} names {named}, so it is not used",
                    folder.display()
                )?;
                (folder, address)
            }
            Self::Unnamed { folder, address } => {
                write!(
                    f,
                    "the folder {} should hold the tokens for {address}, but its {ADDRESS_FILE} is missing or damaged, so it is not used",
                    folder.display()
                )?;
                (folder, address)
            }
            Self::NotAFolder { folder, address } => {
                write!(
                    f,
                    "{} should be the folder of the tokens for {address}, but it is a link or not a folder, so it is not used",
                    folder.display()
                )?;
                (folder, address)
            }
            Self::Token(error) => return write!(f, "{error}"),
            Self::Write(detail) => return f.write_str(detail),
        };
        write!(
            f,
            "; fix: rename {}, then retry. Clients whose settings name a file in it need `pseudolife-mcp connect {address} --read-code`.",
            folder.display()
        )
    }
}
impl std::error::Error for StoreError {}

/// The folders under one root, `~/.pseudolife-mcp/banks` for a user.
#[derive(Clone, Debug)]
pub struct BankStore {
    root: PathBuf,
}

impl BankStore {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn for_user() -> io::Result<Self> {
        // Joined name by name: this path goes into the apps' settings, and on
        // Windows it is written with one kind of separator.
        crate::credentials::expand_user(Path::new("~/.pseudolife-mcp"))
            .map(|folder| Self::at(folder.join("banks")))
    }

    /// The folder of an address, whether it is there or not.
    pub fn folder(&self, address: &Address) -> PathBuf {
        self.root.join(address.key())
    }

    /// Store `token` for `app` at `address` and return its file. The file is
    /// written whole or not at all, and one that holds the token already is
    /// left as it is. A token this one takes the place of stays beside it as
    /// a copy.
    pub fn put(
        &self,
        address: &Address,
        app: App,
        token: &str,
        reason: Reason,
    ) -> Result<PathBuf, StoreError> {
        let token = decode_token(token.as_bytes()).map_err(StoreError::Token)?;
        let folder = self.folder(address);
        let _lock = self.claim(address, &folder)?;
        for number in 1..=MOST_NAMES {
            let path = folder.join(app.file(number));
            match held(&path)? {
                Held::Nothing => {
                    files::publish_waiting(&path, token.as_bytes(), false).map_err(write_error)?;
                }
                Held::Token(present) if present == token => return Ok(path),
                Held::Token(present) if number == 1 && reason.replaces() => {
                    files::backup(&path, present.as_bytes()).map_err(write_error)?;
                    files::publish_waiting(&path, token.as_bytes(), true).map_err(write_error)?;
                }
                Held::Unusable if number == 1 && reason.replaces() => {
                    let kept = small_file(&path);
                    match &kept {
                        Some(bytes) => {
                            files::backup(&path, bytes).map_err(write_error)?;
                        }
                        // It cannot be copied, only moved out of the way.
                        None => set_aside(&path)?,
                    }
                    files::publish_waiting(&path, token.as_bytes(), kept.is_some())
                        .map_err(write_error)?;
                }
                Held::Token(_) | Held::Unusable => continue,
            }
            return match held(&path)? {
                Held::Token(present) if present == token => Ok(path),
                _ => Err(StoreError::Write(format!(
                    "the token file {} does not hold what was written; check the folder and retry",
                    path.display()
                ))),
            };
        }
        Err(StoreError::Write(format!(
            "the folder {} holds {MOST_NAMES} other tokens for this program; remove those no client uses and retry",
            folder.display()
        )))
    }

    /// Make and name the folder of `address` and hold it: for a file that
    /// pairing creates in it, which never replaces another.
    pub(crate) fn prepare(&self, address: &Address) -> Result<files::TransactionLock, StoreError> {
        self.claim(address, &self.folder(address))
    }

    /// The file with a token `app` can use at `address`, if there is one:
    /// `<app>.token` when that is usable, else the first of its other names
    /// that is.
    pub fn find(&self, address: &Address, app: App) -> Result<Option<PathBuf>, StoreError> {
        let folder = self.folder(address);
        if !self.usable(address, &folder)? {
            return Ok(None);
        }
        for number in 1..=MOST_NAMES {
            let path = folder.join(app.file(number));
            if let Held::Token(_) = held(&path)? {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    /// Note the bank's fingerprint, as `/health` gives it: a hint only.
    pub fn note_bank(&self, address: &Address, bank: &str) -> Result<(), StoreError> {
        if !fingerprint(bank) {
            return Err(StoreError::Write(
                "the bank's fingerprint is not 16 hexadecimal digits".into(),
            ));
        }
        let folder = self.folder(address);
        let _lock = self.claim(address, &folder)?;
        if self.bank(address).as_deref() == Some(bank) {
            return Ok(());
        }
        files::publish_waiting(
            &folder.join(BANK_FILE),
            format!("{bank}\n").as_bytes(),
            true,
        )
        .map_err(write_error)
    }

    /// The fingerprint noted for `address`: a hint only.
    pub fn bank(&self, address: &Address) -> Option<String> {
        let bytes = state::read(&self.folder(address).join(BANK_FILE), 64).ok()?;
        let bank = std::str::from_utf8(&bytes).ok()?.trim_end().to_owned();
        fingerprint(&bank).then_some(bank)
    }

    /// Make the folder, take its lock and see that it names `address`.
    fn claim(
        &self,
        address: &Address,
        folder: &Path,
    ) -> Result<files::TransactionLock, StoreError> {
        // Before the first write too: nothing is put behind a link.
        self.plain(address, folder)?;
        state::private_dir(folder).map_err(|_| {
            StoreError::Write(format!(
                "the private folder {} could not be made; check its parent folder and retry",
                folder.display()
            ))
        })?;
        let lock = files::TransactionLock::wait_for(folder, LOCK_PATIENCE).map_err(write_error)?;
        if !self.usable(address, folder)? {
            let line = format!("{address}\n");
            files::publish_waiting(&folder.join(ADDRESS_FILE), line.as_bytes(), false)
                .map_err(write_error)?;
        }
        Ok(lock)
    }

    /// Whether the folder names `address`: false while it is missing or has
    /// neither the name nor a token yet, as an interrupted first write
    /// leaves it.
    fn usable(&self, address: &Address, folder: &Path) -> Result<bool, StoreError> {
        self.plain(address, folder)?;
        let unnamed = || StoreError::Unnamed {
            folder: folder.to_path_buf(),
            address: address.clone(),
        };
        let name = folder.join(ADDRESS_FILE);
        if state::exists(&name) {
            return match waited(&name, || open_regular(&name).ok().and_then(read_address))? {
                Some(named) if named == *address => Ok(true),
                Some(named) => Err(StoreError::OtherAddress {
                    folder: folder.to_path_buf(),
                    address: address.clone(),
                    named,
                }),
                None => Err(unnamed()),
            };
        }
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(unnamed()),
        };
        for entry in entries {
            let entry = entry.map_err(|_| unnamed())?;
            if Path::new(&entry.file_name())
                .extension()
                .is_some_and(|extension| extension == "token")
            {
                return Err(unnamed());
            }
        }
        Ok(false)
    }

    /// The folder is this store's own, never a link to another place. A link
    /// above it (a home on another disk) is the private-path rule's matter.
    fn plain(&self, address: &Address, folder: &Path) -> Result<(), StoreError> {
        let link = match fs::symlink_metadata(folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) => !meta.is_dir() || meta.file_type().is_symlink(),
            Err(_) => true,
        };
        if link {
            return Err(StoreError::NotAFolder {
                folder: folder.to_path_buf(),
                address: address.clone(),
            });
        }
        Ok(())
    }
}

/// A program with more tokens for one address than this has another problem.
const MOST_NAMES: usize = 50;

enum Held {
    Nothing,
    Token(String),
    Unusable,
}

/// What a token file of the store holds now.
fn held(path: &Path) -> Result<Held, StoreError> {
    let read = || {
        if !state::exists(path) {
            return Some(Held::Nothing);
        }
        let snapshot = CredentialProvider::new(None, Some(path.to_path_buf()))
            .and_then(|provider| provider.snapshot())
            .ok()?;
        Some(
            snapshot
                .token()
                .map_or(Held::Unusable, |token| Held::Token(token.to_owned())),
        )
    };
    Ok(waited(path, read)?.unwrap_or(Held::Unusable))
}

/// What `read` makes of the store's file at `path`, `None` when it is no such
/// file. One that another program keeps from being read (Windows) is waited
/// for, and is an error after that: nobody knows what it holds, so it is
/// neither usable, nor damaged, nor to be replaced.
fn waited<T>(path: &Path, read: impl Fn() -> Option<T>) -> Result<Option<T>, StoreError> {
    let deadline = Instant::now() + files::IN_USE_PATIENCE;
    let mut failed_before = false;
    loop {
        if let Some(content) = read() {
            return Ok(Some(content));
        }
        if !read_refused_for_use(path) {
            // The other program may have let go just after the read above, so
            // the file is given up only when it fails once more.
            if failed_before {
                return Ok(None);
            }
            failed_before = true;
            continue;
        }
        failed_before = false;
        if Instant::now() >= deadline {
            return Err(StoreError::Write(format!(
                "another program keeps the file {} open; close it and retry",
                path.display()
            )));
        }
        files::pause_in_use();
    }
}

/// `ERROR_SHARING_VIOLATION` or `ERROR_LOCK_VIOLATION`: Windows refuses the
/// read because of another program, not because of the file. It reads as
/// much as a credential does, since a program can lock any part of a file.
fn read_refused_for_use(path: &Path) -> bool {
    use std::io::Read;
    let limit = crate::credentials::MAX_TOKEN_BYTES as u64 + 1;
    cfg!(windows)
        && fs::File::open(path)
            .and_then(|file| file.take(limit).read_to_end(&mut Vec::new()))
            .is_err_and(|error| matches!(error.raw_os_error(), Some(32 | 33)))
}

/// The content of a regular file of a token file's size, for its copy.
fn small_file(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 65536 {
        return None;
    }
    fs::read(path).ok()
}

fn set_aside(path: &Path) -> Result<(), StoreError> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bak-pseudolife-{}", uuid::Uuid::new_v4().simple()));
    files::move_waiting(path, &path.with_file_name(name)).map_err(|error| {
        StoreError::Write(format!(
            "the unusable token file {} could not be moved aside ({error}); rename it and retry",
            path.display()
        ))
    })
}

/// The shape `/health` gives a bank's fingerprint.
fn fingerprint(bank: &str) -> bool {
    bank.len() == 16
        && bank
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn write_error(error: crate::setup::codex::SetupError) -> StoreError {
    StoreError::Write(error.to_string())
}

#[cfg(test)]
#[path = "bank_store_tests.rs"]
pub(crate) mod tests;
