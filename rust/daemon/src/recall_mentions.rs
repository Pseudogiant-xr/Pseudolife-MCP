//! `_mentions` (`memory/recall.py:20-103`): a word-bounded, case-insensitive
//! test of whether a text names an entity. Python compiles the name into an
//! `re.IGNORECASE` str pattern (`_mention_re`, `recall.py:44-53`); this is a
//! hand-written matcher over the same `_sre` Unicode 14 data
//! (`recall_unicode14.rs`), since the `regex` crate's `\w`, `\s` and case
//! folding are not Python's.
//!
//! The pattern is `BEFORE body AFTER`, where body is literal characters and,
//! for each separator run between two non-empty name pieces, `[\s_\-/]+`.
//! Each literal consumes exactly one character. A separator run is always
//! followed by a literal that is not a separator and cannot match one (the
//! generator checks this), so the greedy run never gives a character back:
//! the match from a given start is unique, and so is its end.

use std::collections::HashMap;

use crate::recall_unicode14 as data;

/// `_MARK_REACH` (`recall.py:65`).
const MARK_REACH: usize = 3;

fn contains(ranges: &[(u32, u32)], c: char) -> bool {
    let code = u32::from(c);
    let index = ranges.partition_point(|&(lo, _)| lo <= code);
    index > 0 && code <= ranges[index - 1].1
}

/// `\w` for str patterns: `Py_UNICODE_ISALNUM` or `_`.
pub(crate) fn is_word(c: char) -> bool {
    contains(data::WORD, c)
}

/// `\s` for str patterns: `Py_UNICODE_ISSPACE`.
pub(crate) fn is_space(c: char) -> bool {
    contains(data::SPACE, c)
}

/// `[\s_\-/]`, also `_NAME_SEP`'s split class (`recall.py:38`).
fn is_sep(c: char) -> bool {
    matches!(c, '_' | '-' | '/') || is_space(c)
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

pub(crate) fn is_mark(c: char) -> bool {
    contains(data::MARK, c)
}

/// `_sre.unicode_tolower`: the simple (single code point) lowercase.
fn lower(c: char) -> char {
    let code = u32::from(c);
    let index = data::LOWER.partition_point(|&(start, ..)| start <= code);
    if index == 0 {
        return c;
    }
    let (start, end, step, delta) = data::LOWER[index - 1];
    if code > end || (code - start) % step != 0 {
        return c;
    }
    char::from_u32(code.wrapping_add_signed(delta)).expect("generated lowercase is a char")
}

/// One literal of the compiled name under `re.IGNORECASE`
/// (`re/_compiler.py:_compile`, the LITERAL branch).
enum Literal {
    /// Uncased (`_sre.unicode_iscased` false): only the character itself.
    Exact(char),
    /// Text characters whose lowercase is one of these: the literal's own
    /// lowercase plus its `_EXTRA_CASES` class.
    Folded(Vec<char>),
}

impl Literal {
    fn new(c: char) -> Self {
        if !contains(data::CASED, c) {
            return Literal::Exact(c);
        }
        let lo = lower(c);
        let mut accept = vec![lo];
        if let Ok(index) = data::FIXES.binary_search_by_key(&u32::from(lo), |&(code, _)| code) {
            accept.extend(
                data::FIXES[index]
                    .1
                    .iter()
                    .map(|&k| char::from_u32(k).expect("generated case fix is a char")),
            );
        }
        Literal::Folded(accept)
    }

    fn matches(&self, c: char) -> bool {
        match self {
            Literal::Exact(want) => c == *want,
            Literal::Folded(accept) => accept.contains(&lower(c)),
        }
    }
}

enum Unit {
    Literal(Literal),
    /// `[\s_\-/]+`, greedy.
    Separators,
}

/// `_mention_re`'s body (`recall.py:44-53`): `re.split` on `_NAME_SEP` with
/// the run captured; a run between two non-empty pieces becomes the class,
/// every other piece (leading and trailing runs included) is literal.
fn compile(name: &[char]) -> Vec<Unit> {
    let mut pieces: Vec<(&[char], bool)> = Vec::new();
    let mut start = 0;
    while start <= name.len() {
        let text_end = name[start..]
            .iter()
            .position(|&c| is_sep(c))
            .map_or(name.len(), |offset| start + offset);
        pieces.push((&name[start..text_end], false));
        if text_end == name.len() {
            break;
        }
        let sep_end = name[text_end..]
            .iter()
            .position(|&c| !is_sep(c))
            .map_or(name.len(), |offset| text_end + offset);
        pieces.push((&name[text_end..sep_end], true));
        start = sep_end;
    }
    let mut units = Vec::new();
    for (index, &(piece, separator)) in pieces.iter().enumerate() {
        if separator && !pieces[index - 1].0.is_empty() && !pieces[index + 1].0.is_empty() {
            units.push(Unit::Separators);
        } else {
            units.extend(piece.iter().map(|&c| Unit::Literal(Literal::new(c))));
        }
    }
    units
}

/// The body's end when it matches at `start`, else `None`.
fn body_end(units: &[Unit], text: &[char], start: usize) -> Option<usize> {
    let mut pos = start;
    for unit in units {
        match unit {
            Unit::Literal(literal) => {
                if !text.get(pos).is_some_and(|&c| literal.matches(c)) {
                    return None;
                }
                pos += 1;
            }
            Unit::Separators => {
                let run = text[pos..].iter().take_while(|&&c| is_sep(c)).count();
                if run == 0 {
                    return None;
                }
                pos += run;
            }
        }
    }
    Some(pos)
}

/// `_MENTION_BEFORE` (`recall.py:32`): may a name begin after these
/// characters (nearest last)?
fn may_begin(before: &[char]) -> bool {
    let n = before.len();
    // (?<![\w.])
    if n >= 1 && (is_word(before[n - 1]) || before[n - 1] == '.') {
        return false;
    }
    // (?<!\w['’])
    !(n >= 2 && is_word(before[n - 2]) && is_apostrophe(before[n - 1]))
}

/// `_MENTION_BEFORE` and `_MENTION_AFTER` (`recall.py:32-33`) around a body
/// match, given the characters before it (nearest last) and after it.
fn bounded(before: &[char], after: &[char], s: &Literal) -> bool {
    if !may_begin(before) {
        return false;
    }
    let word_at = |k: usize| after.get(k).is_some_and(|&c| is_word(c));
    // (?!\w)
    if word_at(0) {
        return false;
    }
    // (?!\.\w)
    if after.first() == Some(&'.') && word_at(1) {
        return false;
    }
    // (?!['’](?!s(?!\w))\w)
    if after.first().is_some_and(|&c| is_apostrophe(c)) && word_at(1) {
        let possessive = s.matches(after[1]) && !word_at(2);
        if !possessive {
            return false;
        }
    }
    true
}

/// `_marks_as_letters` (`recall.py:68-71`).
fn marks_as_letters(chars: &[char]) -> Vec<char> {
    chars
        .iter()
        .map(|&c| if is_mark(c) { 'a' } else { c })
        .collect()
}

/// Does the compiled name match at `start`? The pattern must match there in
/// the real text (the `pattern.search` loop) and again with the combining
/// marks within `MARK_REACH` outside the match read as letters
/// (`_mark_bounded`). The body re-matches identically there, so only the
/// lookarounds are re-checked.
fn matches_at(units: &[Unit], text: &[char], start: usize, s: &Literal) -> bool {
    let Some(end) = body_end(units, text, start) else {
        return false;
    };
    if !bounded(&text[..start], &text[end..], s) {
        return false;
    }
    let before = marks_as_letters(&text[start.saturating_sub(MARK_REACH)..start]);
    let after = marks_as_letters(&text[end..(end + MARK_REACH).min(text.len())]);
    bounded(&before, &after, s)
}

/// A text read once, to be asked about many names. A recall asks about every
/// stored name, and trying each one at every position of the text was half
/// of its time.
pub(crate) struct Text {
    chars: Vec<char>,
    /// The positions where a name may begin, filed under `lower` of the
    /// character there. The rest of the match is checked per name.
    starts: HashMap<char, Vec<usize>>,
    /// The possessive `s` (`_MENTION_AFTER`).
    s: Literal,
}

impl Text {
    pub(crate) fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let mut starts: HashMap<char, Vec<usize>> = HashMap::new();
        for (start, &c) in chars.iter().enumerate() {
            let near = marks_as_letters(&chars[start.saturating_sub(MARK_REACH)..start]);
            if may_begin(&chars[..start]) && may_begin(&near) {
                starts.entry(lower(c)).or_default().push(start);
            }
        }
        Text {
            chars,
            starts,
            s: Literal::new('s'),
        }
    }

    /// `_mentions` (`recall.py:82-103`): does the text name `name`?
    ///
    /// No match is missed by looking only under the name's first character.
    /// A compiled name begins with that character as a literal, because a
    /// separator run becomes a class only after a non-empty piece. `Folded`
    /// accepts a character exactly when its `lower` is in the set, and each
    /// member of the set is looked up. `Exact` accepts only the character
    /// itself, which is filed under its own `lower`.
    pub(crate) fn mentions(&self, name: &str) -> bool {
        let Some(first) = name.chars().next() else {
            return false;
        };
        let filed_under = match Literal::new(first) {
            Literal::Exact(c) => vec![lower(c)],
            Literal::Folded(accept) => accept,
        };
        let mut units = None;
        filed_under
            .iter()
            .filter_map(|c| self.starts.get(c))
            .flatten()
            .any(|&start| {
                let units =
                    units.get_or_insert_with(|| compile(&name.chars().collect::<Vec<char>>()));
                matches_at(units, &self.chars, start, &self.s)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    use sha2::{Digest, Sha256};

    const GOLDEN: &str = include_str!("../harness/goldens/recall-mentions.json");

    fn mentions(text: &str, name: &str) -> bool {
        Text::new(text).mentions(name)
    }

    /// The reference: the name tried at every position, with no list of
    /// starts, as `_mentions` runs `pattern.search`.
    fn mentions_at_any_position(text: &str, name: &str) -> bool {
        if text.is_empty() || name.is_empty() {
            return false;
        }
        let units = compile(&name.chars().collect::<Vec<char>>());
        let text: Vec<char> = text.chars().collect();
        let s = Literal::new('s');
        (0..=text.len()).any(|start| matches_at(&units, &text, start, &s))
    }

    #[test]
    fn mentions_matches_python() {
        let cases: Vec<(String, String, bool)> = serde_json::from_str(GOLDEN).unwrap();
        assert!(cases.len() >= 3000, "golden too small: {}", cases.len());
        let mut bad = Vec::new();
        for (text, name, want) in &cases {
            let got = mentions(text, name);
            let reference = mentions_at_any_position(text, name);
            if got != *want || reference != *want {
                bad.push(format!(
                    "{text:?} / {name:?}: rust {got}, every position {reference}, python {want}"
                ));
            }
        }
        assert!(
            bad.is_empty(),
            "{} mismatches:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    fn chars() -> impl Iterator<Item = char> {
        (0..0x110000_u32).filter_map(char::from_u32)
    }

    fn flag_digest(predicate: impl Fn(char) -> bool) -> String {
        let bytes: Vec<u8> = chars().map(|c| u8::from(predicate(c))).collect();
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn tables_match_entire_oracle_range() {
        assert_eq!(flag_digest(is_word), data::WORD_SHA256);
        assert_eq!(
            flag_digest(|c| contains(data::SPACE, c)),
            data::SPACE_SHA256
        );
        assert_eq!(flag_digest(is_mark), data::MARK_SHA256);
        assert_eq!(
            flag_digest(|c| contains(data::CASED, c)),
            data::CASED_SHA256
        );
        let mut digest = Sha256::new();
        for c in chars() {
            digest.update(u32::from(c).to_le_bytes());
            digest.update(u32::from(lower(c)).to_le_bytes());
        }
        assert_eq!(hex::encode(digest.finalize()), data::LOWER_SHA256);
        let mut digest = Sha256::new();
        for &(lo, extra) in data::FIXES {
            digest.update(lo.to_le_bytes());
            digest.update(u32::try_from(extra.len()).unwrap().to_le_bytes());
            for k in extra {
                digest.update(k.to_le_bytes());
            }
        }
        assert_eq!(hex::encode(digest.finalize()), data::FIXES_SHA256);
    }

    #[test]
    fn ignorecase_follows_sre_not_simple_folding() {
        for (text, name, want) in [
            ("the KELVIN scale", "\u{212a}elvin", true),
            ("\u{212a}elvin scale", "kelvin", true),
            ("gıt push", "git", true),
            ("GİT push", "git", true),
            ("ſerver up", "server", true),
            ("ßerver up", "server", false),
            ("ΟΔΟΣ", "οδος", true),
            ("ϑeta", "θeta", true),
            ("payments_db", "payments db", true),
            ("payments_db", "payments", false),
            ("payments - db", "payments_db", true),
            ("node.js", "node", false),
            ("the bench server.", "bench server", true),
            ("don't", "don", false),
            ("server's config", "server", true),
            ("cafe\u{301}", "cafe", false),
        ] {
            assert_eq!(mentions(text, name), want, "{text:?} / {name:?}");
        }
    }

    /// The characters the boundary rules turn on: a digit, the dot, both
    /// apostrophes, the possessive `s`, separators and combining marks.
    const EDGES: &str = "0.'\u{2019}sS_-/ \u{a0}\u{301}\u{940}";

    /// Every character of the case-fix table with its capitals, `EDGES`, and
    /// letters with no case fix.
    fn telling_chars() -> Vec<char> {
        let mut out: Vec<char> = data::FIXES
            .iter()
            .flat_map(|&(code, extra)| std::iter::once(code).chain(extra.iter().copied()))
            .map(|code| char::from_u32(code).unwrap())
            .collect();
        let capitals: Vec<char> = chars()
            .filter(|&c| lower(c) != c && out.contains(&lower(c)))
            .collect();
        out.extend(capitals);
        out.extend(EDGES.chars().chain("aA\u{df}\u{928}\u{4e2d}".chars()));
        out.sort_unstable();
        out.dedup();
        out
    }

    #[test]
    fn a_name_is_found_under_every_form_of_its_first_character() {
        let telling = telling_chars();
        let mut found = HashSet::new();
        for &c in &telling {
            for &t in &telling {
                for (text, name) in [
                    (format!("{t}"), format!("{c}")),
                    (format!("a {t}b"), format!("{c}b")),
                ] {
                    let want = mentions_at_any_position(&text, &name);
                    assert_eq!(mentions(&text, &name), want, "{text:?} / {name:?}");
                    if want {
                        found.insert((c, t));
                    }
                }
            }
        }
        for &(code, extra) in data::FIXES {
            let c = char::from_u32(code).unwrap();
            for t in extra.iter().map(|&k| char::from_u32(k).unwrap()) {
                assert!(found.contains(&(c, t)), "{c:?} never found as {t:?}");
            }
        }
    }

    /// The list of starts may only save work. Random names over the telling
    /// characters in random short texts, where every second character is one
    /// of `EDGES` and every second text holds the name in an accepted spelling.
    #[test]
    fn the_list_of_starts_never_changes_an_answer() {
        let telling = telling_chars();
        let edges: Vec<char> = EDGES.chars().collect();
        let mut state: u64 = 1533;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize % n
        };
        let (mut yes, mut no, mut at_end, mut longer) = (0, 0, 0, 0);
        for round in 0..60_000 {
            let name: Vec<char> = (0..below(5))
                .map(|_| telling[below(telling.len())])
                .collect();
            let mut text: Vec<char> = (0..below(7))
                .map(|_| match below(2) {
                    0 => edges[below(edges.len())],
                    _ => telling[below(telling.len())],
                })
                .collect();
            if round % 2 == 0 {
                let at = below(text.len() + 1);
                for (offset, &c) in name.iter().enumerate() {
                    let literal = Literal::new(c);
                    let spellings: Vec<char> = telling
                        .iter()
                        .copied()
                        .filter(|&t| literal.matches(t))
                        .collect();
                    text.insert(at + offset, spellings[below(spellings.len())]);
                }
                at_end += usize::from(at + name.len() == text.len());
            }
            longer += usize::from(name.len() > text.len());
            let (text, name): (String, String) = (text.iter().collect(), name.iter().collect());
            let want = mentions_at_any_position(&text, &name);
            assert_eq!(mentions(&text, &name), want, "{text:?} / {name:?}");
            if want { yes += 1 } else { no += 1 }
        }
        // The draw covers both answers and both edges of a text.
        assert!(
            yes > 5_000 && no > 5_000 && at_end > 5_000 && longer > 5_000,
            "yes {yes}, no {no}, at the end {at_end}, longer name {longer}"
        );
    }
}
