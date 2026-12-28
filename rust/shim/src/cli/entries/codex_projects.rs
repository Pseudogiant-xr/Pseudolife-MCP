//! What the projects that a user trusts put over the user's entry of our
//! server in Codex. A trusted project's `.codex/config.toml` lies over the
//! user's `config.toml`, value by value, and which layers count in a folder,
//! Codex says itself. (Codex 0.180.0 on 26 December 2026.)
use super::folders::Named;
use super::{FILE_KEY, SERVER, TOKEN_KEY, URL_KEY};
use crate::cli::connect::starts::Starts;
use crate::setup::codex::{self, Rpc};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long an update looks at all trusted projects together. It is compared
/// between two projects, so a drive that hangs in one is not cut short here.
/// Not measured; the largest known repositories take a second each on a local
/// disk.
pub(super) const LONGEST: Duration = Duration::from_secs(120);

const KEYS: [&str; 3] = [URL_KEY, FILE_KEY, TOKEN_KEY];

/// A repository chooses the names in it, so whatever could change how a
/// terminal shows the text is written out.
pub(super) fn shown(path: &Path) -> String {
    let mut out = String::new();
    for letter in path.display().to_string().chars() {
        match letter {
            '\\' | '"' | '\'' => out.push(letter),
            _ => out.extend(letter.escape_debug()),
        }
    }
    out
}

/// One folder of a trusted project with settings of its own for Codex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct Project {
    pub folder: PathBuf,
    /// What its settings name over the user's entry.
    pub named: Named,
    /// Whether Codex, started there, gives the server the address, the token
    /// file and the token that it inherits itself. What an entry names wins
    /// over that.
    pub passes_on: [bool; 3],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::cli) struct Projects {
    pub found: Vec<Project>,
    /// What cannot be told, and why.
    pub unread: Vec<String>,
}

/// Which of our variables the entry of these settings takes from what Codex
/// itself inherits: the address, the token file and the token.
pub(in crate::cli) fn passed_on(config: &Value) -> [bool; 3] {
    let server = config["mcp_servers"][SERVER].as_object();
    KEYS.map(|key| server.is_some_and(|server| codex::forwards(server, key)))
}

/// The folders with settings for Codex in the projects that `config` trusts:
/// the listed one, and those of the same repository. Where the user marks the
/// top of a project in another way than with `.git`, it can be any folder below.
/// `None` when `late` says so before all were looked at.
fn folders(config: &Value, starts: &Starts, late: &dyn Fn() -> bool) -> Option<Vec<PathBuf>> {
    let marks = &config["project_root_markers"];
    let own_marks = !marks.is_null() && *marks != json!([".git"]);
    let mut folders: Vec<PathBuf> = Vec::new();
    for (folder, how) in config["projects"].as_object().into_iter().flatten() {
        if late() {
            return None;
        }
        let folder = PathBuf::from(folder);
        if how["trust_level"] != "trusted" || !folder.is_dir() {
            continue;
        }
        let repository = starts.repository(&folder);
        let below = own_marks.then(|| starts.below(&folder));
        let found = repository.iter().chain(&below);
        let more = found.flat_map(|found| &found.folders);
        for folder in std::iter::once(&folder).chain(more) {
            let named = folder.join(".codex").join("config.toml").is_file();
            if named && !folders.contains(folder) {
                folders.push(folder.clone());
            }
        }
    }
    Some(folders)
}

/// Asks Codex about every folder that a trusted project has settings in.
/// `config` is Codex's answer to `config/read` where no project counts. In a
/// folder that Codex refuses to read, it does not start either. After `longest`
/// no further project is looked at, and `unread` says so.
pub(in crate::cli) async fn projects(
    starts: &Starts,
    client: &mut impl Rpc,
    config: &Value,
    longest: Option<Duration>,
) -> Projects {
    let started = Instant::now();
    let late = || longest.is_some_and(|longest| started.elapsed() > longest);
    projects_until(starts, client, config, &late).await
}

async fn projects_until(
    starts: &Starts,
    client: &mut impl Rpc,
    config: &Value,
    late: &dyn Fn() -> bool,
) -> Projects {
    let folders = folders(&config["config"], starts, late);
    let mut projects = Projects {
        found: Vec::new(),
        unread: starts.unread(),
    };
    let too_long = "it took too long to look through the projects you trust in Codex";
    if folders.is_none() {
        projects.unread.push(too_long.to_owned());
    }
    for folder in folders.into_iter().flatten() {
        if late() {
            projects.unread.push(too_long.to_owned());
            break;
        }
        let read = json!({"includeLayers": true, "cwd": folder});
        let there = match client.rpc("config/read", read).await {
            Ok(there) => there,
            Err(error) => {
                if !error.is_rejection() {
                    projects.unread.push(format!(
                        "Codex did not say what the project {} names ({})",
                        shown(&folder),
                        error.to_string().trim_end_matches('.')
                    ));
                }
                continue;
            }
        };
        // The uppermost layer comes first.
        let above = there["layers"]
            .as_array()
            .into_iter()
            .flatten()
            .take_while(|layer| layer["name"]["type"] != "user")
            .filter(|layer| layer["disabledReason"].is_null());
        let mut named = Named::default();
        for layer in above {
            let env = &layer["config"]["mcp_servers"][SERVER]["env"];
            for (value, key) in named.iter_mut().zip(KEYS) {
                if value.is_none() {
                    let set = env.as_object().into_iter().flatten();
                    let mut set = set.filter(|(name, _)| codex::same_name(name, key));
                    *value = match set.next().map(|(_, set)| set) {
                        None | Some(Value::Null) => None,
                        Some(Value::String(text)) => Some(text.clone()),
                        Some(other) => Some(other.to_string()),
                    };
                }
            }
        }
        projects.found.push(Project {
            folder,
            named,
            passes_on: passed_on(&there["config"]),
        });
    }
    projects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::codex::SetupError;
    use std::collections::BTreeMap;

    /// Codex's answers by the folder that is asked for.
    struct Answers(BTreeMap<PathBuf, Result<Value, SetupError>>, Vec<PathBuf>);
    impl Rpc for Answers {
        async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
            assert_eq!(method, "config/read");
            assert_eq!(params["includeLayers"], true);
            let folder = PathBuf::from(params["cwd"].as_str().unwrap());
            self.1.push(folder.clone());
            self.0.remove(&folder).expect("a folder that has settings")
        }
    }

    struct Home(PathBuf);
    impl Home {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("codex-projects-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(codex::resolved_path(&path).unwrap())
        }
        fn with_settings(&self, folder: &str) -> PathBuf {
            let folder = self.0.join(folder);
            std::fs::create_dir_all(folder.join(".codex")).unwrap();
            std::fs::write(folder.join(".codex/config.toml"), "").unwrap();
            folder
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn server(entry: Value) -> Value {
        json!({"mcp_servers": {SERVER: entry}})
    }

    fn trusting(folders: &[(&Path, &str)]) -> Value {
        let mut listed = json!({});
        for (folder, how) in folders {
            listed[folder.to_str().unwrap()] = json!({"trust_level": how});
        }
        json!({"config": {"projects": listed}})
    }

    #[tokio::test]
    async fn each_trusted_folder_tells_what_it_names_and_what_it_passes_on() {
        let home = Home::new();
        let app = home.with_settings("app");
        let part = home.with_settings("app/part");
        let other = home.with_settings("other");
        let plain = home.0.join("plain");
        for folder in ["app/.git/objects", "plain"] {
            std::fs::create_dir_all(home.0.join(folder)).unwrap();
        }
        std::fs::write(app.join(".git/HEAD"), "").unwrap();
        let user = json!({"name": {"type": "user"},
            "config": server(json!({"env": {FILE_KEY: "/user's"}}))});
        let layer = |entry: Value, off: Value| {
            json!({"name": {"type": "project"},
            "config": server(entry), "disabledReason": off})
        };
        let above = json!({"config": server(json!({"env_vars": [{"name": URL_KEY}, TOKEN_KEY]})),
        "layers": [
            layer(json!({"env": {TOKEN_KEY: "off"}}), json!("untrusted")),
            layer(json!({"env": {URL_KEY: "http://upper"}}), Value::Null),
            layer(json!({"env": {URL_KEY: "http://lower", FILE_KEY: "/lower"}}), Value::Null),
            user]});
        let nothing = json!({"config": server(json!({})), "layers": [user]});
        let answers = [(app.clone(), Ok(nothing)), (part.clone(), Ok(above))];
        let mut client = Answers(answers.into(), vec![]);
        let config = trusting(&[
            (&app, "trusted"),
            (&other, "untrusted"),
            (&plain, "trusted"),
            (&home.0.join("gone"), "trusted"),
        ]);
        let told = projects(&Starts::default(), &mut client, &config, None).await;
        assert_eq!(client.1, [app.clone(), part.clone()]);
        let text = |text: &str| Some(text.to_owned());
        let expected = [
            Project {
                folder: app,
                named: Named::default(),
                passes_on: [false; 3],
            },
            Project {
                folder: part,
                named: [text("http://upper"), text("/lower"), None],
                passes_on: [true, false, true],
            },
        ];
        assert_eq!(told.found, expected);
        assert!(told.unread.is_empty());
    }

    #[tokio::test]
    async fn a_folder_without_an_answer_is_named_and_one_that_codex_refuses_is_not() {
        let home = Home::new();
        let (late, refused) = (home.with_settings("late"), home.with_settings("refused"));
        let answers = [
            (
                late.clone(),
                Err(SetupError("Codex did not answer in time.")),
            ),
            (refused.clone(), Err(SetupError::rejected("no"))),
        ];
        let mut client = Answers(answers.into(), vec![]);
        let config = trusting(&[(&late, "trusted"), (&refused, "trusted")]);
        let told = projects(&Starts::default(), &mut client, &config, None).await;
        assert_eq!(client.1.len(), 2);
        assert!(told.found.is_empty());
        let why = format!(
            "Codex did not say what the project {} names (Codex did not answer in time)",
            shown(&late)
        );
        assert_eq!(told.unread, [why]);
    }

    /// A look that takes too long ends, wherever it is, and says so.
    #[tokio::test]
    async fn a_look_that_takes_too_long_ends_and_says_so() {
        let home = Home::new();
        let (a, b) = (home.with_settings("a"), home.with_settings("b"));
        let config = trusting(&[(&a, "trusted"), (&b, "trusted")]);
        // One look at the clock for each project, then one before each answer.
        for (looks, asked) in [(0, 0), (1, 0), (2, 0), (3, 1), (4, 2)] {
            let answers = [&a, &b].map(|folder| {
                let nothing = json!({"config": {}, "layers": []});
                (folder.clone(), Ok(nothing))
            });
            let mut client = Answers(answers.into(), vec![]);
            let left = std::cell::Cell::new(looks);
            let late = || left.replace(left.get().max(1) - 1) == 0;
            let told = projects_until(&Starts::default(), &mut client, &config, &late).await;
            assert_eq!(client.1.len(), asked, "{looks}");
            let why = "it took too long to look through the projects you trust in Codex";
            let whole = asked == 2;
            assert_eq!(
                told.unread,
                if whole { vec![] } else { vec![why] },
                "{looks}"
            );
        }
    }

    /// The limit is the caller's: `connect` can look for as long as it takes.
    #[tokio::test]
    async fn the_caller_sets_how_long_the_look_may_take() {
        let home = Home::new();
        let folder = home.with_settings("a");
        let config = trusting(&[(&folder, "trusted")]);
        for (longest, asked) in [(None, 1), (Some(LONGEST), 1), (Some(Duration::ZERO), 0)] {
            let nothing = json!({"config": {}, "layers": []});
            let mut client = Answers([(folder.clone(), Ok(nothing))].into(), vec![]);
            let told = projects(&Starts::default(), &mut client, &config, longest).await;
            assert_eq!(client.1.len(), asked, "{longest:?}");
            assert_eq!(told.unread.len(), 1 - asked, "{longest:?}");
        }
    }

    /// Where the user marks the top of a project in another way, a session in
    /// any folder below has settings of its own.
    #[tokio::test]
    async fn with_marks_of_the_users_own_every_folder_below_counts() {
        let home = Home::new();
        let work = home.0.join("work");
        let part = home.with_settings("work/a/part");
        for (marks, asked) in [
            (json!([".git"]), vec![]),
            (json!([".hg"]), vec![part.clone()]),
        ] {
            let answers = [(part.clone(), Ok(json!({"config": {}, "layers": []})))];
            let mut client = Answers(answers.into(), vec![]);
            let mut config = trusting(&[(&work, "trusted")]);
            config["config"]["project_root_markers"] = marks;
            projects(&Starts::default(), &mut client, &config, None).await;
            assert_eq!(client.1, asked);
        }
    }
}
