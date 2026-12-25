//! When two entity names are the same name, so that the deep dream may fold
//! the entities with nobody asked. The fold deletes one of them, so the rule
//! is narrow: a pair it does not recognise costs one line in the review
//! queue, a wrong one costs data.
//!
//! [`key`] is equal for two spellings that differ only in
//!
//! - letter case and canonically equivalent code points (NFC, not NFKC: `x²`
//!   is not `x2`);
//! - quotation marks around words, when they come in pairs. An unpaired mark
//!   counts, since it can be a unit or a prime (`5'`, `5"`, `A'`);
//! - which one separator joins two words: white space or one of `- _ / . :`,
//!   alone or with white space around it.
//!
//! Everything else counts: each letter and digit of each script, each other
//! sign, the order, and where a word ends (`dev server` is not `devserver`).
//! So does a separator that can carry a meaning: any between two digits
//! (`1.2`, `1-2`, `1 2` and `12` are four names), one at either end of the
//! name (`.NET`, `A-`), one set on the front of a word (`-5`), a `-` set on
//! the back of one, and several in a row.

use unicode_normalization::UnicodeNormalization;

use crate::storage::graph::py_lower;

fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn is_separator(c: char) -> bool {
    is_space(c) || "-_/.:".contains(c)
}

/// A quotation mark's plain form, or None.
fn quote(c: char) -> Option<char> {
    match c {
        '\'' | '\u{2018}'..='\u{201b}' | '\u{2039}' | '\u{203a}' => Some('\''),
        '"' | '\u{201c}'..='\u{201f}' | '\u{ab}' | '\u{bb}' => Some('"'),
        '`' => Some('`'),
        _ => None,
    }
}

/// The name's characters, None where a mark of a quoting pair stood. A mark
/// after a letter or digit closes the latest open one of its form; any other
/// opens one when something follows it.
fn unquote(name: &str) -> Vec<Option<char>> {
    let chars: Vec<char> = name.chars().map(|c| quote(c).unwrap_or(c)).collect();
    let mut out: Vec<Option<char>> = chars.iter().copied().map(Some).collect();
    let mut open: Vec<usize> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        if quote(c).is_none() {
            continue;
        }
        let after_word = i > 0 && chars[i - 1].is_alphanumeric();
        let before_text = chars.get(i + 1).is_some_and(|&n| !is_space(n));
        if !after_word && before_text {
            open.push(i);
        } else if let Some(at) = open.iter().rposition(|&o| chars[o] == c) {
            out[open[at]] = None;
            out[i] = None;
            open.truncate(at);
        }
    }
    out
}

/// What the name is compared by (see the module comment). Empty for a name
/// of white space alone.
pub(crate) fn key(name: &str) -> String {
    let composed: String = name.nfc().collect();
    let folded: String = py_lower(&composed).nfc().collect();
    let chars = unquote(&folded);
    let joins = |c: &Option<char>| c.is_none_or(is_separator);
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(c) = chars[i]
            && !is_separator(c)
        {
            out.push(c);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && joins(&chars[i]) {
            i += 1;
        }
        // The run as written, each stretch of white space as one space.
        let mut run = String::new();
        for c in chars[start..i].iter().flatten() {
            if !is_space(*c) {
                run.push(*c);
            } else if !run.ends_with(' ') {
                run.push(' ');
            }
        }
        let (Some(before), Some(after)) = (out.chars().next_back(), chars.get(i)) else {
            out.push_str(run.trim_matches(' '));
            continue;
        };
        let between_digits = before.is_numeric() && after.is_some_and(char::is_numeric);
        let signs: Vec<char> = run.chars().filter(|&c| c != ' ').collect();
        let plain = match signs[..] {
            [] => true,
            [_] if !run.contains(' ') => true,
            [sign] => run.ends_with(' ') && (run.starts_with(' ') || sign != '-'),
            _ => false,
        };
        if plain && !between_digits {
            out.push(' ');
        } else {
            out.push_str(&run);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::key;

    #[test]
    fn spellings_of_one_name_share_a_key() {
        for group in [
            &["release 0.32.0", "Release-0.32.0", "'release 0.32.0'"][..],
            &["PR 2411", "pr-2411", "pr_2411", "PR: 2411", "PR / 2411"],
            &[
                "fixture devserver",
                "'fixture devserver'",
                "\"fixture  devserver\"",
                "`fixture` devserver",
                "\u{201c}Fixture\u{201d} devserver",
                "\u{ab}fixture devserver\u{bb}",
                " fixture\tdevserver ",
            ],
            &["Dr. Smith", "dr smith"],
            &["the 'PR 12' merge", "the PR 12 merge"],
            &["\"it's here\"", "it\u{2019}s here"],
            // Composed and decomposed.
            &["M\u{fc}ller GmbH", "mu\u{308}ller-gmbh"],
            &["\u{212a}elvin", "kelvin"],
            &["\u{6771}\u{4eac} 2024", "\u{6771}\u{4eac}-2024"],
        ] {
            for name in group {
                assert_eq!(key(name), key(group[0]), "{name:?} / {:?}", group[0]);
            }
        }
    }

    #[test]
    fn different_names_have_different_keys() {
        for group in [
            // Signs.
            &["C", "C++", "C#", "C+", "C*", "C@", "C%", "C=", "C&", "(C)"][..],
            &["PR 2411", "PR #2411", "PR (2411)", "PR ~2411"],
            &["R&D", "R/D", "R+D"],
            // Letters of every script, and marks on them.
            &["M\u{fc}ller GmbH", "M\u{f6}ller GmbH", "Muller GmbH"],
            &["\u{6771}\u{4eac} 2024", "\u{5927}\u{962a} 2024", "2024"],
            &[
                "\u{43c}\u{438}\u{440} 1",
                "\u{43c}\u{438}\u{440}\u{44b} 1",
                "1",
            ],
            // A joiner nobody sees still counts.
            &["ab", "a\u{200d}b", "a\u{ad}b"],
            // Order and number of words, and where one ends.
            &["A before B", "B before A"],
            &["very good", "very very good"],
            &["dev server", "devserver"],
            // Digits: every separator between two of them, and a sign.
            &[
                "v 1.2", "v 12", "v 1-2", "v 1 2", "v 1/2", "v 1:2", "v 1_2", "v 1 - 2", "v 1..2",
            ],
            &["3-1", "31", "3 1", "3 -1"],
            &["1.2", "'1' '2'", "\"1\"\"2\""],
            &["gain 5", "gain -5", "gain .5", "gain --5", "gain \u{2212}5"],
            &["\u{661}.\u{662}", "\u{661}\u{662}", "\u{661} \u{662}"],
            // Compatibility forms are other signs.
            &["x2", "x\u{b2}", "x\u{2082}", "\u{ff58}2"],
            // Separators at an end, or set on one word.
            &["NET", ".NET", "NET.", "-NET", "/net"],
            &["A", "A-", "A+"],
            &["O donor", "O- donor", "O -donor"],
            // An unpaired mark is a unit, a prime or an apostrophe.
            &["cable 5", "cable 5'", "cable 5\"", "'cable 5'\""],
            &["A", "A'", "A''"],
            &["dont", "don't", "don t"],
        ] {
            for (n, a) in group.iter().enumerate() {
                for b in &group[n + 1..] {
                    assert_ne!(key(a), key(b), "{a:?} / {b:?}");
                }
            }
        }
    }

    #[test]
    fn a_name_of_nothing_has_an_empty_key() {
        assert_eq!((key(""), key(" \t")), (String::new(), String::new()));
    }
}
