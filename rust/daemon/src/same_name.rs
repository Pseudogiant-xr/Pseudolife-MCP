//! When two entity names are the same name, so that the deep dream may fold
//! the entities with nobody asked. The fold deletes one of them, so the rule
//! is narrow: a pair it does not recognise costs one line in the review
//! queue, a wrong one costs data.
//!
//! [`key`] is equal for two spellings that differ only in
//!
//! - letter case and canonically equivalent code points (NFC, not NFKC: `x²`
//!   is not `x2`);
//! - quotation marks around words, when the marks of that form pair up. When
//!   one is left over all of that form count, since one of them is a unit, a
//!   prime or an apostrophe and which is a guess (`5'`, `A'`, `'the users'
//!   log'`). A mark inside a word is an apostrophe and always counts;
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
/// between two letters or digits is part of the word. One after a letter or
/// digit closes the latest open one of its form; any other opens one when
/// something follows it. A form with a mark left over loses none.
fn unquote(name: &str) -> Vec<Option<char>> {
    let chars: Vec<char> = name.chars().map(|c| quote(c).unwrap_or(c)).collect();
    let mut out: Vec<Option<char>> = chars.iter().copied().map(Some).collect();
    for form in ['\'', '"', '`'] {
        let (mut open, mut pairs, mut left_over) = (Vec::new(), Vec::new(), false);
        for i in (0..chars.len()).filter(|&i| chars[i] == form) {
            let after_word = i > 0 && chars[i - 1].is_alphanumeric();
            let next = chars.get(i + 1);
            if after_word && next.is_some_and(|n| n.is_alphanumeric()) {
                continue;
            }
            if !after_word && next.is_some_and(|&n| !is_space(n)) {
                open.push(i);
            } else if let Some(at) = open.pop() {
                pairs.extend([at, i]);
            } else {
                left_over = true;
            }
        }
        if !left_over && open.is_empty() {
            for i in pairs {
                out[i] = None;
            }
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
        let between_words = before.is_alphanumeric() && after.is_some_and(char::is_alphanumeric);
        let signs: Vec<char> = run.chars().filter(|&c| c != ' ').collect();
        let plain = match signs[..] {
            [] => true,
            _ if !between_words => false,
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
            &["\"it's here\"", "it\u{2019}s here", "'it's here'"],
            &["'O'Connor'", "O'Connor", "o\u{2019}connor"],
            &["'one' and 'two'", "one and two"],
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
            // A separator beside another sign.
            &["site (33,-151)", "site (33, 151)", "site (33,151)"],
            &["offset =-5", "offset = 5", "offset =5"],
            &["fee $5-$10", "fee $5/$10", "fee $5 $10"],
            &["issues #12-#15", "issues #12 #15"],
            // Separators at an end, or set on one word.
            &["NET", ".NET", "NET.", "-NET", "/net"],
            &["A", "A-", "A+"],
            &["O donor", "O- donor", "O -donor"],
            // An unpaired mark is a unit, a prime or an apostrophe.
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
                "'6' x 4' board'",
                "6 x 4' board'",
                "6' x 4 board",
                "6 x 4 board",
            ],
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
