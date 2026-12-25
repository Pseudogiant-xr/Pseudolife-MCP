//! Python's `repr()` of a `str`, as CPython 3.11 writes it (Unicode 14). It
//! reaches what the programs print and what the dreamer's prompts say.
use super::claim_name::forbidden;
use std::fmt::Write as _;

/// `str.isprintable()` for one character: false for the categories C
/// (control, format, surrogate, private use, unassigned) and Z (separators),
/// except the space.
pub fn printable(c: char) -> bool {
    if c.is_ascii() {
        return matches!(c, ' '..='~');
    }
    !(forbidden(c)
        || matches!(
            c,
            '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        ))
}

/// `repr(text)`.
pub fn repr(text: &str) -> String {
    repr_points(text.chars().map(u32::from))
}

/// `repr()` of the string with these code points. A Python string may hold
/// half of a surrogate pair, which a Rust one cannot.
pub fn repr_points(points: impl Iterator<Item = u32> + Clone) -> String {
    let has = |wanted: char| points.clone().any(|point| point == u32::from(wanted));
    let quote = if has('\'') && !has('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for point in points {
        match char::from_u32(point) {
            Some('\t') => out.push_str("\\t"),
            Some('\n') => out.push_str("\\n"),
            Some('\r') => out.push_str("\\r"),
            Some(c) if c == quote || c == '\\' => out.extend(['\\', c]),
            Some(c) if printable(c) => out.push(c),
            _ => {
                let _ = match point {
                    0..=0xff => write!(out, "\\x{point:02x}"),
                    0x100..=0xffff => write!(out, "\\u{point:04x}"),
                    _ => write!(out, "\\U{point:08x}"),
                };
            }
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// One byte for each code point, 1 where CPython 3.11's
    /// `str.isprintable()` is false, the surrogates among them.
    #[test]
    fn printable_matches_cpython_for_every_code_point() {
        let mut digest = Sha256::new();
        for point in 0u32..0x110000 {
            digest.update([u8::from(!char::from_u32(point).is_some_and(printable))]);
        }
        let hex: String = digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex,
            "10f3e8a1b84df7714ac73421b5926a08caeef376bf02a2e8e36b76965d734973"
        );
    }

    #[test]
    fn repr_matches_cpython() {
        for (text, want) in [
            ("pl_bank", "'pl_bank'"),
            ("", "''"),
            ("it's", "\"it's\""),
            ("both ' and \"", "'both \\' and \"'"),
            ("a\\b\tc\nd\re\x01\x7f", "'a\\\\b\\tc\\nd\\re\\x01\\x7f'"),
            ("caf\u{e9}\u{a0}\u{2028}", "'caf\u{e9}\\xa0\\u2028'"),
            // Python 3.11 escapes unassigned (U+0378, U+1FFFF) and private-use
            // (U+E000) code points, and keeps a Unicode 14 addition (U+1FAE8 is
            // unassigned there, U+1F979 is assigned).
            (
                "\u{378}\u{e000}\u{1ffff}\u{1f979}\u{1fae8}",
                "'\\u0378\\ue000\\U0001ffff\u{1f979}\\U0001fae8'",
            ),
        ] {
            assert_eq!(repr(text), want);
        }
    }

    #[test]
    fn half_a_surrogate_pair_is_escaped() {
        assert_eq!(
            repr_points([0x27, 0xd83d, 0x1f600, 0xdc80].into_iter()),
            "\"'\\ud83d\u{1f600}\\udc80\""
        );
    }
}
