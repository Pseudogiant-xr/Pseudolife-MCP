//! When two entity names are the same name, so that the deep dream may fold
//! the entities with nobody asked. The fold deletes one of them, so the rule
//! is narrow: a pair it does not recognise costs one line in the review
//! queue, a wrong one costs data.
//!
//! [`key`] is equal for two spellings that differ only in
//!
//! - letter case and canonically equivalent code points (NFC, not NFKC: `x²`
//!   is not `x2`);
//! - one pair of quotation marks around the whole name (or one inside the
//!   other). A mark anywhere else counts, since it can be a unit, a prime or
//!   an apostrophe (`5'`, `A'`, `O'Connor`) and pairing marks up inside a
//!   name is a guess. So does a single mark before the name with one after a
//!   digit at its end: `'90s panel 6'` may be a panel of six feet;
//! - which one separator joins two words: white space or one of `- _ / . :`,
//!   alone or with white space around it.
//!
//! Everything else counts: each letter and digit of each script, each other
//! sign, the order, and where a word ends (`dev server` is not `devserver`).
//! So does a separator that can carry a meaning: any between two digits
//! (`1.2`, `1-2`, `1 2` and `12` are four names), one beside a character that
//! is no letter or digit (`(3,-1)`, `$5-$10`), one at either end of the name
//! (`.NET`, `A-`), one set on the front of a word (`-5`), a `-` set on the
//! back of one, and several in a row.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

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

/// `name` without white space at its ends and the quotation marks around it.
fn unquote(name: &str) -> &str {
    let mut name = name.trim_matches(is_space);
    loop {
        let mut inner = name.chars();
        let (Some(first), Some(last)) = (inner.next(), inner.next_back()) else {
            return name;
        };
        let inside = inner.as_str().trim_matches(is_space);
        let chars: Vec<char> = inside.chars().collect();
        let word = |i: Option<usize>| {
            i.and_then(|i| chars.get(i))
                .is_some_and(|c| c.is_alphanumeric())
        };
        let encloses = quote(first).is_some()
            && first == last
            && (0..chars.len())
                .all(|i| chars[i] != first || word(i.checked_sub(1)) && word(Some(i + 1)));
        let unit = first == '\'' && inside.ends_with(char::is_numeric);
        if !encloses || unit || inside.is_empty() {
            return name;
        }
        name = inside;
    }
}

/// What the name is compared by (see the module comment). Empty for a name
/// of white space alone.
pub(crate) fn key(name: &str) -> String {
    let composed: String = name.nfc().collect();
    let folded: String = py_lower(&composed)
        .nfc()
        .map(|c| quote(c).unwrap_or(c))
        .collect();
    let mut rest = unquote(&folded);
    let mut out = String::new();
    while let Some(at) = rest.find(is_separator) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail.find(|c| !is_separator(c)).unwrap_or(tail.len());
        rest = &tail[end..];
        // The run as written, each stretch of white space as one space.
        let mut run = String::new();
        for c in tail[..end].chars() {
            if !is_space(c) {
                run.push(c);
            } else if !run.ends_with(' ') {
                run.push(' ');
            }
        }
        // A mark on a letter (the dot of a lower-cased `İ`) is part of it.
        let before = out.chars().rev().find(|&c| !is_combining_mark(c));
        let after = rest.chars().next();
        let both = |is: fn(char) -> bool| before.is_some_and(is) && after.is_some_and(is);
        let signs: Vec<char> = run.chars().filter(|&c| c != ' ').collect();
        let joins = match signs[..] {
            [] => true,
            _ if !both(char::is_alphanumeric) => false,
            [_] if !run.contains(' ') => true,
            [sign] => run.ends_with(' ') && (run.starts_with(' ') || sign != '-'),
            _ => false,
        };
        out.push_str(if joins && !both(char::is_numeric) {
            " "
        } else {
            &run
        });
    }
    out + rest
}

/// What a verdict on two canonical names is matched to a name by: [`key`]
/// without quotation marks and separators. `norm_name` writes every separator
/// (and a backslash) as `-`, so a canonical name has lost what [`key`] tells
/// apart; names with one key still agree here.
pub(crate) fn signs(name: &str) -> String {
    key(name)
        .chars()
        .filter(|&c| quote(c).is_none() && !is_separator(c) && c != '\\')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{key, signs};
    use crate::storage::graph::norm_name;

    #[test]
    fn spellings_of_one_name_share_a_key() {
        for group in [
            &["release 0.32.0", "Release-0.32.0", "\"release 0.32.0\""][..],
            &["PR 2411", "pr-2411", "pr_2411", "PR: 2411", "PR / 2411"],
            &[
                "fixture devserver",
                "'fixture devserver'",
                "\"fixture  devserver\"",
                "`fixture-devserver`",
                "\u{2018}Fixture devserver\u{2019}",
                "\"'Fixture devserver'\"",
                "\u{ab}fixture devserver\u{bb}",
                " fixture\tdevserver ",
            ],
            &["Dr. Smith", "dr smith"],
            &["\"it's here\"", "it\u{2019}s here", "'it's here'"],
            &["'O'Connor'", "O'Connor", "o\u{2019}connor"],
            // Composed and decomposed.
            &["M\u{fc}ller GmbH", "mu\u{308}ller-gmbh"],
            &["\u{212a}elvin", "kelvin"],
            &["\u{6771}\u{4eac} 2024", "\u{6771}\u{4eac}-2024"],
            // Lower case leaves a combining dot on the last letter.
            &[
                "AR\u{15e}\u{130}V\u{130} ADI",
                "'AR\u{15e}\u{130}V\u{130}-ADI'",
            ],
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
            &["v 1.2", "v 12", "v 1-2", "v 1 2", "v 1/2", "v 1:2", "v 1_2"],
            &["v 1 2", "v 1 - 2", "v 1..2", "v 1. 2"],
            &["3-1", "31", "3 1", "3 -1"],
            &["gain 5", "gain -5", "gain .5", "gain --5", "gain \u{2212}5"],
            &["\u{661}.\u{662}", "\u{661}\u{662}", "\u{661} \u{662}"],
            // Compatibility forms are other signs.
            &["x2", "x\u{b2}", "x\u{2082}", "\u{ff58}2"],
            // A separator beside another sign.
            &["site (33,-151)", "site (33, 151)", "site (33,151)"],
            &["offset =-5", "offset = 5", "offset =5"],
            &["fee $5-$10", "fee $5/$10", "fee $5 $10"],
            &["issues #12-#15", "issues #12 #15"],
            // Separators at an end, or set on one word.
            &["NET", ".NET", "NET.", "-NET", "/net"],
            &["A", "A-", "A+"],
            &["O donor", "O- donor", "O -donor"],
            // A mark inside the name is a unit, a prime or an apostrophe.
            &["cable 5", "cable 5'", "cable 5\"", "'cable 5'\""],
            &["A", "A'", "A''"],
            &["dont", "don't", "don t"],
            &["'O'Connor'", "O Connor'", "O Connor", "'O Connor"],
            &[
                "'the users' log'",
                "the users' log",
                "the users log'",
                "the users log",
            ],
            &[
                "6' x 4' board",
                "'6' x 4' board'",
                "6 x 4' board'",
                "6 x 4 board",
            ],
            &[
                "'90s \"Fence Panel 6'\"",
                "90s Fence Panel 6",
                "'90s Fence Panel 6'",
            ],
            &["the 'PR 12' merge", "the PR 12 merge"],
            // The last mark may be a unit; the documents name this exception.
            &["release 0.32.0", "'release 0.32.0'"],
            &["1.2", "12", "'1' '2'", "\"1\"\"2\""],
            &["1' 2", "1'\"2\"", "1 2"],
            &["12 \"1\"\"2\"", "\"1\"\"2\" 12"],
        ] {
            for (n, a) in group.iter().enumerate() {
                for b in &group[n + 1..] {
                    assert_ne!(key(a), key(b), "{a:?} / {b:?}");
                }
            }
        }
    }

    /// A name without white space, quotation marks and separators, but with
    /// a bar where a separator or white space stood between two digits: what
    /// two names must share before they may be one.
    fn bare(name: &str) -> String {
        let (mut out, mut apart) = (String::new(), false);
        for c in name.chars().filter(|c| !"'\"".contains(*c)) {
            if " -.".contains(c) {
                apart = true;
                continue;
            }
            if apart && c.is_ascii_digit() && out.ends_with(|p: char| p.is_ascii_digit()) {
                out.push('|');
            }
            out.push(c);
            apart = false;
        }
        out
    }

    /// The rule may be narrower than `bare`, never wider: every name of up to
    /// five characters of an alphabet with each kind the rule tells apart.
    #[test]
    fn names_with_one_key_differ_in_nothing_that_counts() {
        const ALPHABET: [char; 9] = ['1', '2', 'a', ' ', '-', '.', '\'', '"', '#'];
        let mut names = vec![String::new()];
        let mut first = std::collections::HashMap::new();
        for _ in 0..5 {
            names = names
                .iter()
                .flat_map(|n| ALPHABET.map(|c| format!("{n}{c}")))
                .collect();
            for name in &names {
                let on_record = signs(&norm_name(name));
                let (want, verdict, other) = first
                    .entry(key(name))
                    .or_insert_with(|| (bare(name), on_record.clone(), name.clone()));
                assert_eq!(bare(name), *want, "{name:?} / {other:?}");
                // A verdict on canonical names finds each spelling.
                assert_eq!(on_record, *verdict, "{name:?} / {other:?}");
            }
        }
        assert_eq!(names.len(), 9usize.pow(5));
    }

    #[test]
    fn a_name_of_nothing_has_an_empty_key() {
        assert_eq!((key(""), key(" \t")), (String::new(), String::new()));
    }
}
