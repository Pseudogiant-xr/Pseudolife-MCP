//! The places where an app keeps the address and the token file of its bank,
//! with one way to read each of them and one way to change it.
//!
//! An app can have several places: Claude Code has its registration, the
//! settings its hooks use and the registrations of single projects. Each
//! place holds a whole pair of its own, so each can change alone.
//!
//! - [`Place::read`] gives the entry exactly as the place holds it.
//! - [`Place::replace`] puts another pair into it: address and token file in
//!   one atomic write, and only while the place still holds the entry that
//!   was read. The rest of the entry and of the file stays as it is, and a
//!   save the app makes at the same moment is kept.
//!
//! The token file is there before `replace` is called: this module never
//! writes one, and never opens one.
//!
//! What the commands write today keeps its form, so `json` also holds their
//! two ways to save a file: [`json::save_env`] (`connect` and the installers'
//! Claude Code steps, a copy beside the file) and [`json::exchange`] (Claude
//! Desktop and Google Antigravity, compared with what was read). Codex's two
//! places are written by `setup::codex` through Codex's own versioned
//! interface; `codex` gives them the same two operations.
pub(in crate::cli) mod codex;
pub(in crate::cli) mod json;
#[cfg(test)]
mod tests;

pub(in crate::cli) const SERVER: &str = "pseudolife-memory";
pub(in crate::cli) const DESKTOP_SERVER: &str = "pseudolife-desktop";
pub(in crate::cli) const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
pub(in crate::cli) const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
pub(in crate::cli) const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";

/// A bank's address and the token file that goes with it, spelled as the
/// entry spells them. They are only ever written together.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::cli) struct Pair {
    pub url: String,
    pub file: String,
}

/// One setting of an entry.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::cli) enum Setting {
    Unset,
    Text(String),
    /// There, but not as text.
    Other,
}

/// A text as a message or a failed test may show it: a path as it is, of an
/// address the scheme and the host, and nothing of any other text, because a
/// person can have put a token into it.
fn shown(text: &str) -> String {
    let drive = |text: &str| {
        let mut letters = text.chars();
        letters
            .next()
            .is_some_and(|letter| letter.is_ascii_alphabetic())
            && letters.next() == Some(':')
            && matches!(letters.next(), Some('/' | '\\'))
    };
    if text.starts_with(['/', '~', '\\']) || drive(text) {
        return text.to_owned();
    }
    match text.split_once("://") {
        Some((scheme, rest)) if !rest.contains('@') => {
            let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
            let more = if host.len() < rest.len() { "/.." } else { "" };
            format!("{scheme}://{host}{more}")
        }
        _ => "..".to_owned(),
    }
}

impl std::fmt::Debug for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pair({:?}, {:?})", shown(&self.url), shown(&self.file))
    }
}

impl std::fmt::Debug for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unset => f.write_str("Unset"),
            Self::Text(text) => write!(f, "Text({:?})", shown(text)),
            Self::Other => f.write_str("Other"),
        }
    }
}

impl Setting {
    pub(in crate::cli) fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Unset | Self::Other => None,
        }
    }
}

/// How an entry reaches its bank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Kind {
    /// It starts a program and gives it the pair in its environment.
    Program,
    /// It is itself a set of environment variables, or a saved connection.
    Settings,
    /// The app sends the requests itself; a token is in a header.
    Http,
    /// Not one this client can read.
    Other,
}

/// An entry as its place holds it.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::cli) struct Entry {
    pub kind: Kind,
    pub url: Setting,
    pub file: Setting,
    /// The entry holds a token itself: as a setting, or in a header.
    pub literal: bool,
    /// All of it, compared before a write.
    whole: Whole,
}

#[derive(Clone, PartialEq)]
enum Whole {
    Json(crate::cli::connect::pyjson::J),
    /// The server's table in Codex's user configuration.
    Codex(serde_json::Map<String, serde_json::Value>),
    /// Codex's saved connection, which holds nothing else.
    Connection(String, String),
}

/// An entry can hold a token, and a message or a failed test prints it.
impl std::fmt::Debug for Whole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("..")
    }
}

impl Entry {
    /// Whether another pair can go into the entry as it is. A new address
    /// must not stand beside a token of the entry's own, which stays, and a
    /// reference is somebody's own arrangement.
    fn changeable(&self) -> Result<(), String> {
        let settings = [&self.url, &self.file];
        let why = if !matches!(self.kind, Kind::Program | Kind::Settings) {
            "it has another form"
        } else if settings
            .iter()
            .any(|held| **held == Setting::Other || held.text().is_some_and(|t| t.contains('$')))
        {
            "it takes its address or its token file from somewhere else"
        } else if self.literal && self.file.text().is_none_or(str::is_empty) {
            "it holds a token itself"
        } else {
            return Ok(());
        };
        Err(format!("the entry was not changed: {why}"))
    }

    /// The pair, when the entry names both halves as text.
    pub(in crate::cli) fn pair(&self) -> Option<Pair> {
        matches!(self.kind, Kind::Program | Kind::Settings)
            .then(|| {
                Some(Pair {
                    url: self.url.text()?.to_owned(),
                    file: self.file.text()?.to_owned(),
                })
            })
            .flatten()
    }
}

/// What a place holds now.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::cli) enum Found {
    /// No file, or no entry of ours in it.
    Nothing,
    Entry(Entry),
    /// The file cannot be read, and why.
    Unreadable(String),
}

/// How a [`Place::replace`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Replaced {
    /// The place holds the new pair. The earlier file is kept at `backup`,
    /// when there was something to write.
    Done { backup: Option<std::path::PathBuf> },
    /// The place holds something else by now, and nothing was written.
    Changed,
}

/// One place of one app.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "install, update and connect change entries through it next"
)]
pub(in crate::cli) enum Place {
    Json(json::Place),
    /// Codex's registration, under this Codex home.
    CodexRegistration(std::path::PathBuf),
    /// The connection Codex's hooks use, under this Codex home.
    CodexConnection(std::path::PathBuf),
}

#[allow(
    dead_code,
    reason = "install, update and connect change entries through it next"
)]
impl Place {
    pub(in crate::cli) async fn read(&self) -> Found {
        match self {
            Self::Json(place) => place.read(),
            Self::CodexRegistration(home) => codex::read_registration(home).await,
            Self::CodexConnection(home) => codex::read_connection(home),
        }
    }

    /// Put `new` in place of `expected`. `Err` says why the place is not known
    /// to hold it, and what was kept when a write ended halfway.
    pub(in crate::cli) async fn replace(
        &self,
        expected: &Entry,
        new: &Pair,
    ) -> Result<Replaced, String> {
        match self {
            Self::Json(place) => place.replace(expected, new),
            Self::CodexRegistration(home) => codex::replace_registration(home, expected, new).await,
            Self::CodexConnection(home) => codex::replace_connection(home, expected, new),
        }
    }
}
