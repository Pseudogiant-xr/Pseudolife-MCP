//! What the setup steps ask about a token file in the folder of its bank
//! ([`crate::bank_store`]).
use crate::bank_address::Address;
use crate::bank_store::{ADDRESS_FILE, App, BankStore, Reason, check};
use crate::credentials::CredentialProvider;
use std::path::{Path, PathBuf};

/// The token in a file, when this client can use it.
pub(crate) fn token(file: &Path) -> Option<String> {
    CredentialProvider::new(None, Some(file.to_path_buf()))
        .and_then(|provider| provider.snapshot())
        .ok()?
        .token()
        .map(str::to_owned)
}

/// Whether `held`, the token file an entry names, is the login for `url`
/// that a person means with `given`: it lies in the folder of that address
/// and holds the same token. An entry then keeps the file it has, so running
/// an installer again changes nothing.
pub(crate) fn same(url: &str, held: &str, given: &str) -> bool {
    let (held, given) = (Path::new(held), Path::new(given));
    let stored = held
        .parent()
        .is_some_and(|folder| std::fs::symlink_metadata(folder.join(ADDRESS_FILE)).is_ok());
    stored
        && check(held, url).is_ok()
        && token(held).zip(token(given)).is_some_and(|(held, given)| {
            crate::board::identity::constant_time_equal(held.as_bytes(), given.as_bytes())
        })
}

/// Why a token for `url` may not be put at `target`, a path that a person
/// typed: it lies in the folder of another address, so the client would
/// refuse the token there. Asked before anything is written.
pub(crate) fn other_folder(target: &Path, url: &str) -> Option<String> {
    let refusal = check(target, url).err()?;
    let whose = refusal
        .stored
        .map_or("a bank it does not name".to_owned(), |address| {
            address.to_string()
        });
    Some(format!(
        "{} lies in the folder for the logins of {whose}, not of {}. Name a file outside that folder",
        target.display(),
        refusal.wanted
    ))
}

/// Whether token files where `file` lies are this client's to make: in its own
/// folder, or in the one of the bank at `url`.
pub(crate) fn makes(file: &Path, url: &str) -> bool {
    let Some(folder) = file.parent() else {
        return false;
    };
    let same = |ours: &Path| crate::runtime::same_path(folder, ours);
    crate::credentials::expand_user(Path::new("~/.pseudolife-mcp")).is_ok_and(|ours| same(&ours))
        || Address::parse(url).is_ok_and(|address| {
            BankStore::for_user().is_ok_and(|store| same(&store.folder(&address)))
        })
}

/// Store a token that a person or an installer gave for `url` in this run,
/// once the bank has accepted it.
pub(crate) fn keep(app: App, url: &str, token: &str) -> Result<PathBuf, String> {
    let address =
        Address::parse(url).map_err(|_| crate::daemon_url::INVALID_URL_MESSAGE.to_owned())?;
    BankStore::for_user()
        .map_err(|error| error.to_string())?
        .put(&address, app, token, Reason::Given)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_is_the_same_only_with_its_own_address_and_token() {
        let root = crate::setup::codex::resolved_path(&std::env::temp_dir())
            .unwrap()
            .join(format!("bank-login-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&root).unwrap();
        let here = "http://127.0.0.1:8765";
        let store = BankStore::at(root.join("banks"));
        let stored = |url: &str, token: &str| {
            store
                .put(
                    &Address::parse(url).unwrap(),
                    App::Codex,
                    token,
                    Reason::Given,
                )
                .unwrap()
        };
        let plain = |name: &str, token: &str| {
            let path = root.join(name);
            crate::board::state::atomic_create(&path, token.as_bytes()).unwrap();
            path
        };
        let held = stored(here, "one");
        let far = stored("https://bank.example.com", "one");
        let (given, other) = (plain("given.token", "one"), plain("other.token", "two"));
        let missing = root.join("missing.token");
        for (held, given, wanted) in [
            (&held, &given, true),
            (&held, &other, false),
            (&held, &missing, false),
            (&missing, &given, false),
            // The folder of another address, and a file in none.
            (&far, &given, false),
            (&plain("copy.token", "one"), &given, false),
        ] {
            assert_eq!(
                same(here, held.to_str().unwrap(), given.to_str().unwrap()),
                wanted,
                "{held:?} {given:?}"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
