//! The bank's address, from the registrations of this machine's clients, for an
//! update that was given none. Only addresses are read, never a token, and the
//! address found gets the same unauthenticated release question as any other.
use super::read_json;
use crate::runtime::registrations;
use crate::setup::codex;
use serde_json::Value;

/// What the clients say together.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::cli::update) enum Named {
    One(String),
    /// Not one address: what was found instead, for the error that follows.
    Not(String),
}

/// How a client is called in what the user reads.
pub(super) fn client_name(client: &str) -> &str {
    match client {
        "claude-code" => "Claude Code",
        "claude-desktop" => "Claude Desktop",
        "gemini" => "Gemini CLI",
        "codex" => "Codex",
        other => other,
    }
}

/// The address a registration itself names, `None` when it names none, or an
/// error when it is not one. An HTTP registration names its origin.
pub(super) fn address(item: &Value) -> Result<Option<String>, ()> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    if item.get("command").is_some() {
        return text(&item["env"]["PSEUDOLIFE_MCP_DAEMON_URL"])
            .map(|url| crate::daemon_url::validate(&url).map_err(|_| ()))
            .transpose();
    }
    let url = ["url", "httpUrl"].iter().find_map(|key| text(&item[*key]));
    url.and_then(|url| reqwest::Url::parse(&url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .map(|url| Some(url.origin().ascii_serialization()))
        .ok_or(())
}

/// Claude Code's registrations for single projects, which its own file holds
/// too. `update` moves none of them, but one can name another bank.
fn projects(claude: &Value) -> impl Iterator<Item = &Value> {
    let projects = claude["projects"].as_object();
    projects
        .into_iter()
        .flat_map(|projects| projects.values())
        .filter_map(|project| project["mcpServers"].get(registrations::SERVER))
}

/// Every client's name and the address its registration names. Antigravity's
/// entry is left out: `update` itself completes that one.
fn found() -> Result<Vec<(String, Option<String>)>, String> {
    let mut found = Vec::new();
    registrations::visit_entries(&|_| true, &mut |client, _, _, item| {
        let who = client_name(client).to_owned();
        let url = address(item)
            .map_err(|()| format!("the address in {who}'s registration cannot be read"))?;
        found.push((who, url));
        Ok(())
    })?;
    for item in projects(&read_json(&registrations::claude_registrations())?) {
        let url = address(item).map_err(|()| {
            "the address in a project's Claude Code registration cannot be read".to_owned()
        })?;
        found.push(("Claude Code in one project".to_owned(), url));
    }
    let settings = read_json(&registrations::claude_config_dir().join("settings.json"))?;
    if let Some(url) = settings["env"]["PSEUDOLIFE_MCP_DAEMON_URL"].as_str() {
        let url = crate::daemon_url::validate(url)
            .map_err(|_| "the address in Claude Code's settings.json cannot be read")?;
        found.push(("Claude Code's settings.json".to_owned(), Some(url)));
    }
    let saved = codex::connection_path(&registrations::codex_home());
    if let Some((url, _)) = codex::read_connection(&saved).map_err(|e| e.to_string())? {
        let url = codex::validated_daemon_url(&url).map_err(|e| e.to_string())?;
        found.push(("Codex's saved connection".to_owned(), Some(url)));
    }
    Ok(found)
}

fn agreed(found: Result<Vec<(String, Option<String>)>, String>) -> Named {
    let found = match found {
        Ok(found) => found,
        Err(why) => return Named::Not(format!("The clients on this machine were asked: {why}")),
    };
    let Some(first) = found.iter().find_map(|(_, url)| url.clone()) else {
        return Named::Not("No client on this machine names an address".to_owned());
    };
    // `localhost` is not 127.0.0.1 here: another program can hold the same
    // port on the other address family, and nothing has asked either yet.
    let origin = |url: &str| reqwest::Url::parse(url).ok().map(|url| url.origin());
    let same = |url: &str| origin(url).is_some_and(|url| Some(url) == origin(&first));
    if found
        .iter()
        .all(|(_, url)| url.as_deref().is_some_and(same))
    {
        return Named::One(first);
    }
    let named: Vec<_> = found
        .iter()
        .map(|(who, url)| format!("{who} {}", url.as_deref().unwrap_or("no address")))
        .collect();
    Named::Not(format!(
        "The clients on this machine do not name one address: {}",
        named.join(", ")
    ))
}

/// The one address every registered client names.
pub(in crate::cli::update) fn named() -> Named {
    agreed(found())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "https://bank.example.com";
    const B: &str = "https://other.example.com";

    #[test]
    fn only_one_address_that_every_client_names_counts() {
        let list = |items: &[(&str, Option<&str>)]| {
            agreed(Ok(items
                .iter()
                .map(|(who, url)| ((*who).to_owned(), url.map(str::to_owned)))
                .collect()))
        };
        assert_eq!(list(&[("Codex", Some(A))]), Named::One(A.into()));
        let same = "https://BANK.example.com:443";
        assert_eq!(
            list(&[("Codex", Some(A)), ("Gemini CLI", Some(same))]),
            Named::One(A.into())
        );
        // A tunnel is an address like any other.
        let tunnel = "http://127.0.0.1:9000";
        assert_eq!(list(&[("Codex", Some(tunnel))]), Named::One(tunnel.into()));
        let alias = "http://localhost:9000";
        for (items, parts) in [
            (vec![("Codex", Some(A)), ("Gemini CLI", Some(B))], [A, B]),
            (
                vec![("Codex", Some(tunnel)), ("Gemini CLI", Some(alias))],
                [tunnel, alias],
            ),
            (
                vec![("Codex", Some(A)), ("Gemini CLI", None)],
                [A, "Gemini CLI no address"],
            ),
        ] {
            let Named::Not(why) = list(&items) else {
                panic!("{items:?} gave an address");
            };
            assert!(parts.iter().all(|part| why.contains(part)), "{why}");
        }
        for nobody in [vec![], vec![("Codex", None)]] {
            assert!(matches!(list(&nobody), Named::Not(why) if why.starts_with("No client")));
        }
        assert!(matches!(agreed(Err("x".into())), Named::Not(_)));
    }

    #[test]
    fn a_project_of_claude_codes_counts() {
        let entry = json!({"command": "x"});
        let claude = json!({"mcpServers": {registrations::SERVER: {"command": "own"}}, "projects": {
            "/a": {"mcpServers": {registrations::SERVER: entry}},
            "/b": {"mcpServers": {"other": {}}},
            "/c": {},
            "/d": null,
        }});
        assert_eq!(projects(&claude).collect::<Vec<_>>(), [&entry]);
        for none in [json!(null), json!({"projects": []})] {
            assert_eq!(projects(&none).count(), 0);
        }
    }

    #[test]
    fn an_address_is_read_without_its_token() {
        let stdio = |env: Value| address(&json!({"command": "x", "env": env}));
        let own = json!({"PSEUDOLIFE_MCP_DAEMON_URL": A, "PSEUDOLIFE_MCP_TOKEN_FILE": "/absent"});
        assert_eq!(stdio(own), Ok(Some(A.into())));
        assert_eq!(stdio(json!({})), Ok(None));
        assert_eq!(
            stdio(json!({"PSEUDOLIFE_MCP_DAEMON_URL": "${BANK}"})),
            Err(())
        );
        let http = json!({"type": "http", "url": format!("{A}/mcp")});
        assert_eq!(address(&http), Ok(Some(A.into())));
        assert_eq!(address(&json!({"type": "http"})), Err(()));
    }
}
