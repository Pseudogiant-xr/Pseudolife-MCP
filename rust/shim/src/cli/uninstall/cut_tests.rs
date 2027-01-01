use super::*;

fn cut(text: &str, ways: &[Vec<At>]) -> String {
    json_without(text, ways).unwrap().expect("something to cut")
}

fn names(way: &[&str]) -> Vec<String> {
    way.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn an_entry_goes_and_every_other_byte_stays() {
    let ours = way(&["mcpServers", "ours"]);
    // First, in the middle and last; with the file's own way of writing it.
    for (text, left) in [
        (
            "{\n\t\"mcpServers\": {\n\t\t\"ours\": {\"command\": \"x\"},\n\t\t\"b\" : { }\n\t}\n}",
            "{\n\t\"mcpServers\": {\n\t\t\"b\" : { }\n\t}\n}",
        ),
        (
            "{\"a\":1.50,\"mcpServers\":{\"a\":{},  \"ours\":[1,\"}\"],\"b\":\"\\u00e9\"}}\r\n",
            "{\"a\":1.50,\"mcpServers\":{\"a\":{},  \"b\":\"\\u00e9\"}}\r\n",
        ),
        (
            "{\"mcpServers\": {\n  \"a\": {},\n  \"ours\": {}\n}}",
            "{\"mcpServers\": {\n  \"a\": {}\n}}",
        ),
        (
            "{\"mcpServers\": {\n  \"ours\": {}\n}}",
            "{\"mcpServers\": {}}",
        ),
    ] {
        assert_eq!(cut(text, std::slice::from_ref(&ours)), left);
    }
    assert_eq!(json_without("{\"mcpServers\": {}}", &[ours]).unwrap(), None);
}

#[test]
fn comments_stay_and_do_not_mislead() {
    let text = "{\n  // \"ours\": {} is below\n  \"s\": {\n    \"a\": 1, /* , */\n    // mine\n    \"ours\": 2 // tail\n  }\n}";
    let left = cut(text, &[way(&["s", "ours"])]);
    assert!(left.contains("// \"ours\": {} is below"), "{left}");
    assert!(left.contains("/* , */") && left.contains("// mine") && left.contains("// tail"));
    assert_eq!(json(&left).unwrap(), json("{\"s\": {\"a\": 1}}").unwrap());
}

#[test]
fn several_items_of_one_list_are_named_as_the_file_numbers_them() {
    let item = |index| {
        let mut way = way(&["l"]);
        way.push(At::Item(index));
        way
    };
    assert_eq!(
        cut("{\"l\": [0, 1, 2, 3, 4]}", &[item(0), item(2), item(4)]),
        "{\"l\": [1, 3]}"
    );
}

#[test]
fn a_name_that_is_there_twice_changes_nothing() {
    let twice = "{\"s\": {\"ours\": 1, \"ours\": 2}}";
    assert!(json_without(twice, &[way(&["s", "ours"])]).is_err());
    assert!(json_without("{\"s\": ", &[way(&["s", "ours"])]).is_err());
}

const USERS: &str = "# my settings\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"other\"\nargs = [\n  \"[mcp_servers.pseudolife-memory]\",\n]\n";

#[test]
fn a_toml_table_goes_with_its_subtables() {
    let ours = names(&["mcp_servers", "pseudolife-memory"]);
    let table = "\n[mcp_servers.pseudolife-memory]\ncommand = \"p\"\nrequired = true\n\n[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_DAEMON_URL = \"u\"\n";
    // At the end, and between two of the user's.
    let at_end = format!("{USERS}{table}");
    let left = toml_without(&at_end, std::slice::from_ref(&ours)).unwrap();
    assert_eq!(left.as_deref(), Some(USERS));
    let after = "[tui]\n# about the theme\ntheme = 'dark'\n";
    let between = format!("{USERS}{table}\n{after}");
    let left = toml_without(&between, std::slice::from_ref(&ours)).unwrap();
    assert_eq!(left, Some(format!("{USERS}\n{after}")));
    // One with a similar name is another server.
    let similar = at_end.replace("pseudolife-memory", "pseudolife-memory-2");
    assert_eq!(toml_without(&similar, &[ours]).unwrap(), None);
}

/// The comparison of values cannot see a comment, and it can be a server
/// that the user switched off.
#[test]
fn a_comment_is_never_cut() {
    let off = "# [mcp_servers.off]\n# command = \"o\"\n";
    let ours = "[mcp_servers.p]\ncommand = \"p#1\"\n";
    let env = "[mcp_servers.p.env]\nA = \"#\"\n";
    let after = "[tui]\ntheme = 'dark'\n";
    let left = |text: &str| {
        toml_without(text, &[names(&["mcp_servers", "p"])])
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        left(&format!("{ours}\n{off}\n{env}\n{after}")),
        format!("{off}\n{after}")
    );
    // Behind a setting, behind a header, and inside a list.
    let inside = "[mcp_servers.p] # one\r\ncommand = \"p#1\" # two\r\nargs = [ # three\r\n  '#', # four\r\n]\r\n";
    assert_eq!(left(inside), "# one\r\n# two\r\n# three\r\n# four\r\n");

    let ours = way(&["s", "ours"]);
    for (text, kept) in [
        (
            "{\"s\": {\n  \"ours\": { // one\n    \"a\": \"//no\", /* two */ \"b\": 1 // three\n  },\n  \"z\": 1\n}}",
            "{\"s\": {\n  // one\n/* two */ // three\n\"z\": 1\n}}",
        ),
        (
            "{\"s\": {\n  \"z\": 1,\n  \"ours\": {} // one\n}}",
            "{\"s\": {\n  \"z\": 1 // one\n}}",
        ),
        ("{\"s\": {\"ours\": [ // one\n 1]}}", "{\"s\": {// one\n}}"),
    ] {
        assert_eq!(cut(text, std::slice::from_ref(&ours)), kept);
    }
}

#[test]
fn one_setting_of_a_table_goes_alone() {
    let text = "[mcp_servers.p]\ncommand = \"p\" # mine\nrequired = true\ncwd = \"/w\"\n";
    let left = toml_without(text, &[names(&["mcp_servers", "p", "required"])]).unwrap();
    assert_eq!(
        left.as_deref(),
        Some("[mcp_servers.p]\ncommand = \"p\" # mine\ncwd = \"/w\"\n")
    );
}

#[test]
fn dotted_and_quoted_names_are_read_as_toml_reads_them() {
    let key = "/h/hooks.json:session_start:0:0";
    let text = format!(
        "[hooks.state]\n[hooks.state.\"{key}\"]\ntrusted_hash = \"a\"\n[hooks.state.\"other\"]\ntrusted_hash = \"b\"\n"
    );
    let left = toml_without(&text, &[names(&["hooks", "state", key])]).unwrap();
    assert_eq!(
        left.as_deref(),
        Some("[hooks.state]\n[hooks.state.\"other\"]\ntrusted_hash = \"b\"\n")
    );
    let dotted = "mcp_servers.p.command = \"p\"\nmcp_servers.q.command = \"q\"\n";
    let left = toml_without(dotted, &[names(&["mcp_servers", "p"])]).unwrap();
    assert_eq!(left.as_deref(), Some("mcp_servers.q.command = \"q\"\n"));
}

/// An inline table holds ours beside another server: nothing is guessed.
#[test]
fn a_form_that_cannot_be_taken_apart_changes_nothing() {
    let text = "mcp_servers = { p = { command = \"p\" }, q = { command = \"q\" } }\n";
    let failed = toml_without(text, &[names(&["mcp_servers", "p"])]);
    assert_eq!(failed.unwrap_err(), UNKNOWN_FORM);
}

const SHIPPED: &str = include_str!("../../../../../examples/CLAUDE.memory.md");

#[test]
fn the_block_of_this_release_is_known() {
    let shipped = SHIPPED.replace("\r\n", "\n");
    assert_eq!(block(shipped.as_bytes(), false), Block::Ours(Vec::new()));
}

#[test]
fn a_shipped_block_goes_and_an_edited_one_stays() {
    let shipped = SHIPPED.replace("\r\n", "\n");
    let own = "# Mine\n\n- a rule\n";
    // As Claude Code's step appends it, and as Codex's does.
    for (gap, separated) in [("", false), ("\n\n", true)] {
        let file = format!("{own}{gap}{shipped}");
        assert_eq!(
            block(file.as_bytes(), separated),
            Block::Ours(own.as_bytes().to_vec())
        );
        let windows = file.replace('\n', "\r\n");
        assert_eq!(
            block(windows.as_bytes(), separated),
            Block::Ours(own.replace('\n', "\r\n").into_bytes())
        );
        let edited = file.replacen("memory", "Memory!", 3);
        assert_eq!(block(edited.as_bytes(), separated), Block::Changed);
    }
    assert_eq!(block(own.as_bytes(), true), Block::None);
    // The file had no line end, and the user wrote on right below.
    let file = format!("mine\n\n{shipped}more\n");
    assert_eq!(
        block(file.as_bytes(), true),
        Block::Ours(b"mine\nmore\n".to_vec())
    );
}
