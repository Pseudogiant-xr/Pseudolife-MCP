//! Who works with the login in Claude Code's settings beside its hooks.
//!
//! The login in the settings stays where it is while another server of Claude
//! Code depends on it (seen with Claude Code 2.1.358 on 27 December 2026).
//!
//! What is looked at: every server in Claude Code's own file, for the user and
//! for each project it lists, and in the `.mcp.json` of those projects.
use super::folders::{HeldUp, Named, pair_again};
use super::json::{self, Part, Place};
use super::{Entry, FILE_KEY, Kind, SERVER, Setting, URL_KEY};
use crate::bank_address::Address;
use crate::bank_store::App;
use crate::cli::connect::files::{self, Read};
use crate::cli::connect::pyjson::J;
use crate::daemon_url::DEFAULT_URL;
use std::path::Path;

/// Who stands in the way when Claude Code's settings go from `before` to
/// `after`.
pub(in crate::cli) fn held_up(before: &Named, after: &Named) -> Option<HeldUp> {
    // Without a place for the file there is none for the settings either.
    let registration = json::claude_registration().ok()?;
    among(&registration.blocks(), before, after)
}

/// [`held_up`] among the servers of the blocks that `blocks` lie in.
pub(super) fn among(blocks: &[Place], before: &Named, after: &Named) -> Option<HeldUp> {
    let [_, file, _] = before;
    if file == &after[1] {
        return None;
    }
    let url = after[0].as_deref().unwrap_or(DEFAULT_URL);
    let settings = Address::parse(url).ok();
    let file = file.as_deref().filter(|file| !file.is_empty());
    let mut unread = None;
    for block in blocks {
        let servers = match block.servers() {
            Ok(servers) => servers,
            Err(why) => {
                unread.get_or_insert(HeldUp::Unread(why));
                continue;
            }
        };
        for (server, entry) in servers {
            if let Some(address) = borrows(&entry, file, settings.as_ref()) {
                return Some(HeldUp::By {
                    // A repository can choose the name, so it is shown quoted,
                    // with every control character written out.
                    who: format!(
                        "the server {server:?}{}, connected to {address},",
                        in_project(block)
                    ),
                    way_out: way_out(block, &server, url),
                });
            }
        }
    }
    unread
}

/// The address of an entry that works with the settings' token `file`, or can
/// do so, and would no longer once that is one for `settings` alone.
fn borrows(entry: &Entry, file: Option<&str>, settings: Option<&Address>) -> Option<String> {
    let names = |text: &str, variable: &str| {
        ["}", ":"].map(|end| text.contains(&format!("${{{variable}{end}"))) != [false; 2]
    };
    let takes_the_file = match &entry.file {
        Setting::Unset => true,
        Setting::Text(own) => names(own, FILE_KEY),
        Setting::Other => false,
    };
    // One of another form can still name its address: `Other` keeps it.
    if !matches!(entry.kind, Kind::Program | Kind::Other) || !takes_the_file {
        return None;
    }
    let url = match &entry.url {
        Setting::Text(url) => url,
        Setting::Other if entry.kind == Kind::Other => {
            return Some("an address that cannot be told".into());
        }
        // Without an address it follows the settings as a whole.
        Setting::Unset | Setting::Other => return None,
    };
    if names(url, URL_KEY) {
        return None;
    }
    if url.contains('$') {
        return Some("an address from a variable".into());
    }
    let address = Address::parse(url).ok()?;
    let refused = |file: &str| {
        crate::credentials::expand_user(Path::new(file))
            .is_ok_and(|file| crate::bank_store::check(&file, url).is_err())
    };
    // One that is refused today already loses nothing.
    let stays = settings == Some(&address) || file.is_some_and(refused);
    (!stays).then(|| address.to_string())
}

fn in_project(block: &Place) -> String {
    match &block.part {
        Part::Project(folder) | Part::Shared(folder) => format!(" of the project {folder}"),
        Part::Registration | Part::Settings => String::new(),
    }
}

/// What a person does so that the settings can change, the command first.
fn way_out(block: &Place, server: &str, url: &str) -> String {
    let (folder, scope) = match &block.part {
        Part::Project(folder) if server == SERVER => (folder, "local"),
        Part::Shared(folder) if server == SERVER => (folder, "project"),
        Part::Registration if server == SERVER => return pair_again(App::ClaudeCode, url),
        _ => return format!("Give that entry a {FILE_KEY} of its own"),
    };
    format!(
        "If both are the same bank, run in {folder}: claude mcp remove {SERVER} --scope {scope}. Otherwise give that entry a {FILE_KEY} of its own"
    )
}

impl Place {
    /// This registration and the block of every project that can hold a
    /// server: in the same file, and in the project's own `.mcp.json`.
    fn blocks(&self) -> Vec<Place> {
        let mut found = vec![self.clone()];
        // Claude Code keeps an empty block for every folder it was started in.
        found.extend(self.projects_where(|place, data| {
            let (_, block) = place.way.split_last().expect("a way to the entry");
            json::at(data, block).is_some_and(J::truthy)
        }));
        found
    }

    /// Every server in the block this entry lies in, by its name, or which
    /// file cannot be read.
    fn servers(&self) -> Result<Vec<(String, Entry)>, String> {
        let why = match files::read_json(&self.path) {
            Ok(Read::Missing) => return Ok(Vec::new()),
            Ok(Read::Ok(data)) => {
                let (_, block) = self.way.split_last().expect("a way to the entry");
                let servers = json::at(&data, block).and_then(J::as_dict);
                return Ok(servers
                    .into_iter()
                    .flatten()
                    .map(|(name, entry)| (name.clone(), self.entry(entry)))
                    .collect());
            }
            // Claude Code goes on without a project's file that it cannot read.
            Ok(Read::Error(_)) if matches!(self.part, Part::Shared(_)) => return Ok(Vec::new()),
            Ok(Read::Error(why)) => why,
            Err(why) => why.to_string(),
        };
        Err(format!("{} cannot be read ({why})", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::TOKEN_KEY;
    use super::*;
    use serde_json::{Value, json};

    const HERE: &str = "http://127.0.0.1:8765";
    const THERE: &str = "https://bank.example.com";

    /// Whether a server with this entry stands in the way when the settings
    /// go from `file` to a file in the folder of the bank at `HERE`.
    #[test]
    fn who_works_with_the_settings_login_stands_in_the_way() {
        let home = std::env::temp_dir().join(format!("borrowers-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&home.join("there")).unwrap();
        let address = home.join("there").join(crate::bank_store::ADDRESS_FILE);
        crate::board::state::atomic_create(&address, b"https://bank.example.com:443\n").unwrap();
        let place = json::claude_registration_in(home.join("claude.json"));
        let loose = home.join("loose.token").display().to_string();
        let there = home.join("there/x.token").display().to_string();
        let new = home.join("here/claude-code.token").display().to_string();
        let program = |env: Value| json!({"command": "x", "env": env});
        let cases = [
            (
                "a tokenless server",
                program(json!({URL_KEY: THERE})),
                &loose,
                true,
            ),
            (
                "the file of its bank",
                program(json!({URL_KEY: THERE})),
                &there,
                true,
            ),
            (
                "refused already",
                program(json!({URL_KEY: "https://b.example"})),
                &there,
                false,
            ),
            (
                "no login there yet",
                program(json!({URL_KEY: THERE})),
                &String::new(),
                true,
            ),
            (
                "nothing changes",
                program(json!({URL_KEY: THERE})),
                &new,
                false,
            ),
            (
                "the same bank",
                program(json!({URL_KEY: "HTTP://127.0.0.1:8765/"})),
                &loose,
                false,
            ),
            (
                "another name",
                program(json!({URL_KEY: "http://localhost:8765"})),
                &loose,
                true,
            ),
            (
                "a file of its own",
                program(json!({URL_KEY: THERE, FILE_KEY: "/x"})),
                &loose,
                false,
            ),
            (
                "no file on purpose",
                program(json!({URL_KEY: THERE, FILE_KEY: ""})),
                &loose,
                false,
            ),
            // The file wins over it, in the client as well.
            (
                "a token of its own",
                program(json!({URL_KEY: THERE, TOKEN_KEY: "t"})),
                &loose,
                true,
            ),
            (
                "the file by its name",
                program(json!({URL_KEY: THERE, FILE_KEY: "${PSEUDOLIFE_MCP_TOKEN_FILE}"})),
                &loose,
                true,
            ),
            (
                "the address by its name",
                program(json!({URL_KEY: "${PSEUDOLIFE_MCP_DAEMON_URL:-http://x}"})),
                &loose,
                false,
            ),
            (
                "an unknown address",
                program(json!({URL_KEY: "${MINE}"})),
                &loose,
                true,
            ),
            (
                "a longer name",
                program(json!({URL_KEY: "${PSEUDOLIFE_MCP_DAEMON_URL_REMOTE}"})),
                &loose,
                true,
            ),
            ("no address", program(json!({"OTHER": "1"})), &loose, false),
            ("no variables", json!({"command": "x"}), &loose, false),
            (
                "over HTTP",
                json!({"type": "http", "url": THERE}),
                &loose,
                false,
            ),
        ];
        for (what, server, file, wanted) in cases {
            let data = json!({"mcpServers": {"other": server}});
            std::fs::write(&place.path, data.to_string()).unwrap();
            let before = [Some(HERE.into()), Some(file.clone()), None];
            let after = [Some(HERE.into()), Some(new.clone()), None];
            let found = among(std::slice::from_ref(&place), &before, &after);
            assert_eq!(found.is_some(), wanted, "{what}: {found:?}");
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// Windows takes our variables in every spelling, so such a server works
    /// with the settings' login as well.
    #[test]
    fn a_server_with_another_spelling_of_the_address_stands_in_the_way() {
        let place = json::claude_registration_in("claude.json".into());
        let (url, file) = (URL_KEY.to_lowercase(), FILE_KEY.to_lowercase());
        let here = Address::parse(HERE).unwrap();
        let borrowed = |env: Value, windows: bool| {
            let server = json!({"command": "x", "env": env}).to_string();
            let server = crate::cli::connect::pyjson::loads(&server)
                .unwrap()
                .unwrap();
            borrows(
                &place.entry_on(&server, windows),
                Some("/loose"),
                Some(&here),
            )
        };
        let there = Some("https://bank.example.com:443");
        for (env, who) in [
            (json!({&url: THERE}), there),
            (json!({&url: THERE, URL_KEY: THERE}), there),
            (
                json!({&url: THERE, URL_KEY: HERE}),
                Some("an address that cannot be told"),
            ),
            (json!({&url: HERE}), None),
            (json!({&url: THERE, &file: "/its.token"}), None),
            (json!({&file: "/its.token", URL_KEY: THERE}), None),
            (json!({"path": THERE}), None),
        ] {
            assert_eq!(borrowed(env.clone(), true).as_deref(), who, "{env}");
        }
        // Elsewhere it is another variable, so the address is the settings'.
        assert_eq!(borrowed(json!({&url: THERE}), false), None);
    }

    /// Every block of the user's file and of the listed projects is looked at,
    /// one without our own server too, and the line says where it is.
    #[test]
    fn every_block_of_claude_codes_file_and_its_projects_is_looked_at() {
        let home = std::env::temp_dir().join(format!("borrowers-{}", uuid::Uuid::new_v4()));
        let work = home.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let place = json::claude_registration_in(home.join("claude.json"));
        let folder = work.to_str().unwrap();
        let block =
            |name: &str| json!({"mcpServers": {name: {"command": "x", "env": {URL_KEY: THERE}}}});
        let empty = json!({"mcpServers": {}});
        let own = |user: &Value, project: &Value| {
            let mut data = user.clone();
            data["projects"] = json!({folder: project});
            data
        };
        for (own, shared, parts) in [
            (
                own(&block(SERVER), &empty),
                None,
                ["connect http://127.0.0.1:8765", "its"],
            ),
            (
                own(&block("b"), &empty),
                None,
                ["the server \"b\", connected", "Give that entry"],
            ),
            (own(&empty, &block(SERVER)), None, [folder, "--scope local"]),
            (own(&empty, &block("b")), None, [folder, "Give that entry"]),
            (
                own(&empty, &empty),
                Some(block(SERVER)),
                [folder, "--scope project"],
            ),
            (
                own(&empty, &empty),
                Some(block("b\u{1b}[2J\u{202e}")),
                [folder, r#"the server "b\u{1b}[2J\u{202e}" of"#],
            ),
        ] {
            std::fs::write(&place.path, own.to_string()).unwrap();
            let file = work.join(".mcp.json");
            let _ = std::fs::remove_file(&file);
            if let Some(shared) = &shared {
                std::fs::write(&file, shared.to_string()).unwrap();
            }
            let before = [None, Some("/x/loose.token".into()), None];
            let after = [Some(HERE.into()), Some("/x/new.token".into()), None];
            let Some(HeldUp::By { who, way_out }) = among(&place.blocks(), &before, &after) else {
                panic!("{own} {shared:?}");
            };
            let line = format!("{who} its {way_out}");
            for part in parts {
                assert!(line.contains(part), "{part}: {line}");
            }
        }
        // Claude Code's own file has to be readable; a project's need not be.
        let named = [None, None, None];
        let new = [Some(HERE.into()), Some("/x".into()), None];
        std::fs::write(work.join(".mcp.json"), "{").unwrap();
        std::fs::write(&place.path, own(&empty, &empty).to_string()).unwrap();
        assert_eq!(among(&place.blocks(), &named, &new), None);
        std::fs::write(&place.path, "{").unwrap();
        let found = among(&place.blocks(), &named, &new);
        assert!(
            matches!(&found, Some(HeldUp::Unread(why)) if why.contains("claude.json")),
            "{found:?}"
        );
        std::fs::remove_dir_all(&home).unwrap();
    }
}
