//! Takes single entries out of a settings file and leaves every other byte
//! as it is.
//!
//! The file's text is never written anew from its values. Each function finds
//! where an entry begins and ends, takes out those bytes, and then compares
//! the values of the two texts: what is left must be exactly the old values
//! without the entry. Where that does not hold (a name that is there twice, a
//! form this module does not know), it changes nothing and says so.
//!
//! That comparison cannot see a comment, and no installer writes one. So a
//! comment is never cut: one that stood inside an entry stays in its place.
use crate::cli::connect::pyjson::{self, J};
use crate::runtime::registrations::without_comments;
use std::ops::Range;

/// One step on the way to an entry in a JSON file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum At {
    Key(String),
    Item(usize),
}

/// A way of names only.
pub(super) fn way(names: &[&str]) -> Vec<At> {
    names
        .iter()
        .map(|name| At::Key((*name).to_owned()))
        .collect()
}

const UNKNOWN_FORM: &str = "it is written in a form that this command cannot take apart safely";

/// A JSON text's values. Comments are allowed, as Gemini CLI allows them.
pub(super) fn json(text: &str) -> Result<J, String> {
    let plain = blanked(text)?;
    let plain = plain.strip_prefix('\u{feff}').unwrap_or(&plain);
    if pyjson::py_strip(plain).is_empty() {
        return Ok(J::Dict(Vec::new()));
    }
    pyjson::loads(plain)
        .map_err(|why| why.to_string())?
        .ok_or_else(|| "it is not valid JSON".to_owned())
}

/// `text` with every comment blanked, each other byte where it was.
fn blanked(text: &str) -> Result<String, String> {
    String::from_utf8(without_comments(text.as_bytes())).map_err(|_| UNKNOWN_FORM.to_owned())
}

/// The value at `way`.
pub(super) fn value<'a>(data: &'a J, way: &[At]) -> Option<&'a J> {
    way.iter().try_fold(data, |node, at| match (node, at) {
        (J::Dict(members), At::Key(name)) => members.iter().find(|(n, _)| n == name).map(|m| &m.1),
        (J::List(items), At::Item(index)) => items.get(*index),
        _ => None,
    })
}

fn without(data: &mut J, way: &[At]) -> bool {
    let Some((last, parents)) = way.split_last() else {
        return false;
    };
    let mut node = data;
    for at in parents {
        let next = match (node, at) {
            (J::Dict(members), At::Key(name)) => members
                .iter_mut()
                .find(|(n, _)| n == name)
                .map(|member| &mut member.1),
            (J::List(items), At::Item(index)) => items.get_mut(*index),
            _ => None,
        };
        let Some(next) = next else { return false };
        node = next;
    }
    match (node, last) {
        (J::Dict(members), At::Key(name)) => {
            let before = members.len();
            members.retain(|(n, _)| n != name);
            members.len() + 1 == before
        }
        (J::List(items), At::Item(index)) if *index < items.len() => {
            items.remove(*index);
            true
        }
        _ => false,
    }
}

/// `text` without the entries at `ways`; an entry that is not there is
/// passed over. `None` when there was nothing to take out.
///
/// The items of one list are named as `text` numbers them.
pub(super) fn json_without(text: &str, ways: &[Vec<At>]) -> Result<Option<String>, String> {
    let mut data = json(text)?;
    let mut ways: Vec<_> = ways
        .iter()
        .filter(|way| value(&data, way).is_some())
        .cloned()
        .collect();
    // The last item first, so that the numbers before it stay true.
    ways.sort_by(|a, b| order(b).cmp(&order(a)));
    ways.dedup();
    let mut out = text.to_owned();
    for way in &ways {
        out = json_cut(&out, way)?;
        if !without(&mut data, way) {
            return Err(UNKNOWN_FORM.into());
        }
    }
    if ways.is_empty() {
        return Ok(None);
    }
    if json(&out)? != data {
        return Err(UNKNOWN_FORM.into());
    }
    Ok(Some(out))
}

fn order(way: &[At]) -> Vec<(usize, &str)> {
    way.iter()
        .map(|at| match at {
            At::Key(name) => (0, name.as_str()),
            At::Item(index) => (*index, ""),
        })
        .collect()
}

/// A member of an object, from its name on, or an item of a list.
struct Child {
    name: Option<String>,
    start: usize,
    value: usize,
    end: usize,
}

fn json_cut(text: &str, way: &[At]) -> Result<String, String> {
    let unknown = || UNKNOWN_FORM.to_owned();
    let plain = blanked(text)?;
    let bytes = plain.as_bytes();
    let mut at = space(bytes, if text.starts_with('\u{feff}') { 3 } else { 0 });
    let (last, parents) = way.split_last().ok_or_else(unknown)?;
    let find = |children: &[Child], at: &At| -> Option<usize> {
        match at {
            At::Item(index) => (*index < children.len()).then_some(*index),
            At::Key(name) => {
                let mut found = children
                    .iter()
                    .enumerate()
                    .filter(|(_, child)| child.name.as_ref() == Some(name));
                let first = found.next()?.0;
                found.next().is_none().then_some(first)
            }
        }
    };
    for step in parents {
        let children = children(bytes, at).ok_or_else(unknown)?;
        at = children[find(&children, step).ok_or_else(unknown)?].value;
    }
    let children = children(bytes, at).ok_or_else(unknown)?;
    let index = find(&children, last).ok_or_else(unknown)?;
    let child = &children[index];
    // What stands between two entries is read from the text itself, so a
    // comment ends it and stays.
    let text_bytes = text.as_bytes();
    let blank = |byte: u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let mut before = child.start;
    while before > 0 && blank(text_bytes[before - 1]) {
        before -= 1;
    }
    let cuts: Vec<Range<usize>> = if index + 1 < children.len() {
        let comma = child.end + position(&bytes[child.end..], b',').ok_or_else(unknown)?;
        let mut end = comma + 1;
        while blank(text_bytes[end]) {
            end += 1;
        }
        vec![child.start..child.end, comma..end]
    } else if index > 0 {
        let from = children[index - 1].end;
        let comma = from + position(&bytes[from..], b',').ok_or_else(unknown)?;
        vec![comma..comma + 1, before.max(comma + 1)..child.end]
    } else {
        // The only one: nothing is left between the brackets but comments.
        let mut end = child.end;
        while blank(text_bytes[end]) {
            end += 1;
        }
        let whole = before == at + 1 && matches!(text_bytes[end], b'}' | b']');
        let to = if whole { end } else { child.end };
        std::iter::once(before..to).collect()
    };
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    for cut in cuts {
        out.push_str(text.get(kept..cut.start).ok_or_else(unknown)?);
        for comment in json_comments(text, &plain, cut.clone()) {
            out.push_str(comment);
            out.push_str(if comment.starts_with("//") { "\n" } else { " " });
        }
        kept = cut.end;
    }
    out.push_str(text.get(kept..).ok_or_else(unknown)?);
    Ok(out)
}

/// The comments in `range` of `text`, whose form without any is `plain`.
fn json_comments<'a>(text: &'a str, plain: &str, range: Range<usize>) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut at = range.start;
    while let Some(start) = (at..range.end).find(|i| text.as_bytes()[*i] != plain.as_bytes()[*i]) {
        let rest = &text[start..range.end];
        let length = if rest.starts_with("//") {
            rest.find(['\r', '\n'])
        } else {
            rest.find("*/").map(|end| end + 2)
        };
        at = start + length.unwrap_or(rest.len());
        found.push(&text[start..at]);
    }
    found
}

fn position(bytes: &[u8], wanted: u8) -> Option<usize> {
    bytes.iter().position(|byte| *byte == wanted)
}

fn space(bytes: &[u8], mut at: usize) -> usize {
    while bytes
        .get(at)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    {
        at += 1;
    }
    at
}

/// The end of the string that begins at `at`.
fn string(bytes: &[u8], at: usize) -> Option<usize> {
    let mut at = at + 1;
    loop {
        match bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
}

/// The end of the value that begins at `at`.
fn end(bytes: &[u8], at: usize) -> Option<usize> {
    match bytes.get(at)? {
        b'"' => string(bytes, at),
        b'{' | b'[' => {
            let mut depth = 0_usize;
            let mut at = at;
            loop {
                match bytes.get(at)? {
                    b'"' => {
                        at = string(bytes, at)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at + 1);
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        }
        _ => {
            let length = bytes[at..]
                .iter()
                .position(|byte| matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'));
            Some(at + length.unwrap_or(bytes.len() - at))
        }
    }
}

/// The members or items of the object or list that begins at `at`.
fn children(bytes: &[u8], at: usize) -> Option<Vec<Child>> {
    let object = match bytes.get(at)? {
        b'{' => true,
        b'[' => false,
        _ => return None,
    };
    let mut found = Vec::new();
    let mut at = space(bytes, at + 1);
    while !matches!(bytes.get(at)?, b'}' | b']') {
        let start = at;
        let mut name = None;
        if object {
            if bytes[at] != b'"' {
                return None;
            }
            let after = string(bytes, at)?;
            name = Some(serde_json::from_slice::<String>(&bytes[at..after]).ok()?);
            at = space(bytes, after);
            if *bytes.get(at)? != b':' {
                return None;
            }
            at = space(bytes, at + 1);
        }
        let end = end(bytes, at)?;
        found.push(Child {
            name,
            start,
            value: at,
            end,
        });
        at = space(bytes, end);
        if *bytes.get(at)? == b',' {
            at = space(bytes, at + 1);
        }
    }
    Some(found)
}

/// A TOML text's values.
pub(super) fn toml(text: &str) -> Result<toml::Value, String> {
    toml::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "it is not valid TOML".to_owned())
}

/// The value at `way` in a TOML file.
pub(super) fn toml_value<'a>(data: &'a toml::Value, way: &[String]) -> Option<&'a toml::Value> {
    way.iter().try_fold(data, |node, name| node.get(name))
}

/// One statement of a TOML file: a header, a setting, or what stands between.
struct Statement {
    range: Range<usize>,
    /// The full way to what it names; `None` for a comment or an empty line.
    names: Option<Vec<String>>,
}

/// The names on the way to the one value in `data`.
fn only_way(data: &toml::Value) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut node = data;
    loop {
        node = match node {
            toml::Value::Table(table) if table.len() == 1 => {
                let (name, value) = table.iter().next()?;
                names.push(name.clone());
                value
            }
            toml::Value::Array(items) if items.len() == 1 => &items[0],
            toml::Value::Table(table) if table.is_empty() => return Some(names),
            _ => return None,
        };
    }
}

fn statements(text: &str) -> Option<Vec<Statement>> {
    let mut found = Vec::new();
    let mut section: Vec<String> = Vec::new();
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    while at < text.len() {
        let line = |from: usize| text[from..].find('\n').map_or(text.len(), |n| from + n + 1);
        let mut end = line(at);
        let first = text[at..end].trim();
        if first.is_empty() || first.starts_with('#') {
            found.push(Statement {
                range: at..end,
                names: None,
            });
            at = end;
            continue;
        }
        let header = first.starts_with('[');
        // A value can go over several lines; it ends where it can be read.
        let parsed = loop {
            match toml::from_str::<toml::Value>(&text[at..end]) {
                Ok(parsed) => break parsed,
                Err(_) if !header && end < text.len() => end = line(end),
                Err(_) => return None,
            }
        };
        let names = if header {
            section = only_way(&parsed)?;
            section.clone()
        } else {
            // `a.b = 1`: the names up to the value, whatever the value is.
            let mut names = section.clone();
            let mut node = &parsed;
            let key = first.split('=').next().unwrap_or_default();
            let dots = toml::from_str::<toml::Value>(&format!("{key}= 0"))
                .ok()
                .and_then(|key| {
                    let mut depth = 0;
                    let mut node = &key;
                    while let toml::Value::Table(table) = node {
                        depth += 1;
                        node = table.values().next()?;
                    }
                    Some(depth)
                })?;
            for _ in 0..dots {
                let (name, value) = node.as_table()?.iter().next()?;
                names.push(name.clone());
                node = value;
            }
            names
        };
        found.push(Statement {
            range: at..end,
            names: Some(names),
        });
        at = end;
    }
    Some(found)
}

/// The comments in one statement: every part from a `#` to the end of its
/// line without which the statement says the same.
fn toml_comments(statement: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let Ok(whole) = toml::from_str::<toml::Value>(statement) else {
        return found;
    };
    let mut at = 0;
    while let Some(start) = statement[at..].find('#').map(|start| at + start) {
        let length = statement[start..].find(['\r', '\n']);
        let end = start + length.unwrap_or(statement.len() - start);
        let without = format!("{}{}", &statement[..start], &statement[end..]);
        if toml::from_str::<toml::Value>(&without).is_ok_and(|same| same == whole) {
            found.push(&statement[start..end]);
            at = end;
        } else {
            at = start + 1;
        }
    }
    found
}

/// Tables that hold nothing are left out: a table that is only there because
/// of what it holds goes with it.
fn pruned(value: &toml::Value) -> toml::Value {
    match value {
        toml::Value::Table(table) => toml::Value::Table(
            table
                .iter()
                .map(|(name, value)| (name.clone(), pruned(value)))
                .filter(|(_, value)| !value.as_table().is_some_and(toml::Table::is_empty))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn toml_remove(data: &mut toml::Value, way: &[String]) {
    let Some((last, parents)) = way.split_last() else {
        return;
    };
    let node = parents
        .iter()
        .try_fold(data, |node, name| node.get_mut(name));
    if let Some(table) = node.and_then(toml::Value::as_table_mut) {
        table.remove(last);
    }
}

/// The numbers of the lines in which `text` sets anything at `way`, without
/// comments and empty lines of their own. None where they cannot be told.
pub(super) fn toml_lines(text: &str, way: &[String]) -> Vec<usize> {
    let ours = |names: &[String]| names.starts_with(way);
    statements(text)
        .into_iter()
        .flatten()
        .filter(|statement| statement.names.as_deref().is_some_and(ours))
        .flat_map(|statement| {
            let first = text[..statement.range.start].matches('\n').count() + 1;
            first..first + text[statement.range].lines().count()
        })
        .collect()
}

/// `text` without the tables and settings at `ways`; one that is not there is
/// passed over. `None` when there was nothing to take out.
pub(super) fn toml_without(text: &str, ways: &[Vec<String>]) -> Result<Option<String>, String> {
    let mut expected = toml(text)?;
    let ways: Vec<_> = ways
        .iter()
        .filter(|way| toml_value(&expected, way).is_some())
        .cloned()
        .collect();
    if ways.is_empty() {
        return Ok(None);
    }
    let found = statements(text).ok_or(UNKNOWN_FORM)?;
    let ours = |statement: &Statement| {
        statement
            .names
            .as_ref()
            .is_some_and(|names| ways.iter().any(|way| names.starts_with(way)))
    };
    let empty = |statement: &Statement| text[statement.range.clone()].trim().is_empty();
    let mut keep: Vec<bool> = Vec::with_capacity(found.len());
    for statement in &found {
        // The empty lines after a statement of ours go with it.
        let after_ours = keep.last() == Some(&false);
        keep.push(!(ours(statement) || (after_ours && empty(statement))));
    }
    let mut out = String::with_capacity(text.len());
    if text.starts_with('\u{feff}') {
        out.push('\u{feff}');
    }
    for (statement, keep) in found.iter().zip(&keep) {
        let written = &text[statement.range.clone()];
        if *keep {
            out.push_str(written);
            continue;
        }
        for comment in toml_comments(written) {
            out.push_str(comment);
            out.push_str(if written.ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            });
        }
    }
    // At the end of the file the empty line before it separates nothing.
    if keep.last() == Some(&false) {
        for ending in ["\r\n\r\n", "\n\n"] {
            if out.ends_with(ending) {
                out.truncate(out.len() - ending.len() / 2);
                break;
            }
        }
    }
    for way in &ways {
        toml_remove(&mut expected, way);
    }
    if pruned(&toml(&out)?) != pruned(&expected) {
        return Err(UNKNOWN_FORM.into());
    }
    Ok(Some(out))
}

/// The versions of `examples/CLAUDE.memory.md` that a release shipped, by
/// length and SHA-256, with LF line ends. `the_block_of_this_release_is_known`
/// fails until a changed block is added here.
const BLOCKS: [(usize, &str); 11] = [
    (
        1380,
        "15558aaf571415d59f76eed7f7340614c3863a49a4c2a5b10cda175c1394a51c",
    ),
    (
        3590,
        "7da9209afc2128044b3fc68d2c7a098b7ca998dab15fb5841229c99f76b1ceeb",
    ),
    (
        4951,
        "b5c15ab8989495eab582a22d0e47111df4f8a04f60903d6764fedbef72c1f4d2",
    ),
    (
        5732,
        "5434f11acf6affd58472306ba75361f678f187cf1e39203b71d571545a0f2f2a",
    ),
    (
        6718,
        "346acae1f5f4d7ee4ee1bc41e54fa8cb337489535ad6206812bcd527f6c34c63",
    ),
    (
        8029,
        "d771bd3e410039e23815820310699a4d0fbaf9423d6197569915ae7e26ca1da1",
    ),
    (
        8657,
        "2876d74f2c4b7bb736137e2bd7aef296b818afb4da93789ff4e4257f07bdcd8e",
    ),
    (
        8948,
        "763e5fb681e36b69fbc0d8cb1a5af2cbd3d19f6e85082a3757819175c58a0d9e",
    ),
    (
        9118,
        "69daba1ff5dddcff208948de0e56fef3faef1968515d47bf9165f7304270e98a",
    ),
    (
        9135,
        "608f6691e4ce902427f8b4ea071d761d618a7d0803a131161a33889a3f4173b5",
    ),
    (
        9129,
        "1ccb3d4b9f57ce34401df6bbba8c265fc962d64ada8bc2c87155107e38ed9679",
    ),
];

/// How each version begins.
const BLOCK_STARTS: [&str; 3] = [
    "<!-- Copy this block into your CLAUDE.md",
    "<!-- The standing memory-loop instructions.",
    "<!-- The full standing memory-loop instructions.",
];

/// What a file of standing instructions holds of our memory block.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Block {
    None,
    /// The file without the block, which is exactly one we shipped.
    Ours(Vec<u8>),
    /// The block is there, but not as any release shipped it.
    Changed,
}

/// `separated`: the installer put an empty line before the block, which goes
/// with it.
pub(super) fn block(bytes: &[u8], separated: bool) -> Block {
    use sha2::{Digest, Sha256};
    let mut out = bytes.to_vec();
    let mut cut = false;
    // More than one can be there: an old one, and one that a later install
    // appended after the user had changed something in it.
    while let Some(range) = (0..out.len())
        .filter(|at| {
            BLOCK_STARTS
                .iter()
                .any(|start| out[*at..].starts_with(start.as_bytes()))
        })
        .find_map(|at| {
            BLOCKS.iter().find_map(|(length, digest)| {
                let mut plain = Vec::with_capacity(*length);
                let mut end = at;
                while plain.len() < *length {
                    let byte = *out.get(end)?;
                    if !(byte == b'\r' && out.get(end + 1) == Some(&b'\n')) {
                        plain.push(byte);
                    }
                    end += 1;
                }
                (format!("{:x}", Sha256::digest(&plain)) == *digest).then_some(at..end)
            })
        })
    {
        let mut start = range.start;
        if separated {
            for gap in [b"\r\n\r\n".as_slice(), b"\n\n"] {
                if out[..start].ends_with(gap) {
                    start -= gap.len();
                    // What the user wrote right below stays a line of its own.
                    if start > 0 && out[start - 1] != b'\n' && range.end < out.len() {
                        start += gap.len() / 2;
                    }
                    break;
                }
            }
        }
        out.drain(start..range.end);
        cut = true;
    }
    if cut {
        return Block::Ours(out);
    }
    let has = |needle: &str| {
        out.windows(needle.len())
            .any(|window| window == needle.as_bytes())
    };
    // The signs by which the installers know that a block is there.
    if [
        "## Memory",
        "pseudolife-memory",
        "RECALL",
        "CAPTURE",
        "REFLECT",
    ]
    .iter()
    .all(|marker| has(marker))
    {
        Block::Changed
    } else {
        Block::None
    }
}

#[cfg(test)]
#[path = "cut_tests.rs"]
mod tests;
