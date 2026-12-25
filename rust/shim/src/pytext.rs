//! Python's spelling of the text this client writes, compares and hashes.
//! Files, answers and audit rows were first written by Python, so these must
//! give CPython's bytes. Every command uses the ones here, except that `move`'s
//! refusals keep their own space test: their file may use no other module.
use std::fmt::Write as _;

/// `repr()` of a Python float: `nan`, `inf`, `-inf`, or the shortest digits
/// that read back.
pub(crate) fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value < 0.0 { "-inf" } else { "inf" }.to_owned();
    }
    crate::float_repr::finite_float(value).expect("a finite float")
}

/// `json.dumps()` of a Python float: as `repr()`, except that JSON spells the
/// others `NaN`, `Infinity` and `-Infinity`.
pub(crate) fn json_float(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value < 0.0 { "-Infinity" } else { "Infinity" }.to_owned();
    }
    float_repr(value)
}

/// `json.dumps()` of one string with `ensure_ascii=ascii`, quotes included.
/// `ascii` also escapes DEL, as CPython does.
pub(crate) fn json_str(out: &mut String, text: &str, ascii: bool) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            '\u{7f}'.. if !ascii => out.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// `str.isspace()` of one character: Unicode's white space and the four
/// information separators U+001C to U+001F.
pub(crate) fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()` with no argument.
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(py_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_floats_match_the_recorded_cpython_reprs() {
        for (value, want) in crate::float_repr_cases::cpython_reprs() {
            assert_eq!(float_repr(value), want);
            assert_eq!(json_float(value), want);
        }
        // 2^49 + 0.25, a tie at sixteen digits that no recorded table holds.
        assert_eq!(
            float_repr(562_949_953_421_312.0 + 0.25),
            "562949953421312.2"
        );
        assert_eq!(float_repr(0.0), "0.0");
        assert_eq!(float_repr(-0.0), "-0.0");
    }

    #[test]
    fn repr_and_json_spell_the_other_floats_differently() {
        for (value, repr, json) in [
            (f64::NAN, "nan", "NaN"),
            (-f64::NAN, "nan", "NaN"),
            (f64::INFINITY, "inf", "Infinity"),
            (f64::NEG_INFINITY, "-inf", "-Infinity"),
        ] {
            assert_eq!(float_repr(value), repr);
            assert_eq!(json_float(value), json);
        }
    }
    /// `json.dumps(s, ensure_ascii=...)` of every character in one string,
    /// by its SHA-256 on CPython; surrogates are no Rust characters.
    #[test]
    fn strings_match_cpython_for_every_character() {
        use sha2::{Digest, Sha256};
        let every: String = ('\0'..=char::MAX).collect();
        for (ascii, want) in [
            (
                true,
                "990d69fa67b7e2bf13ab781ecd44ff0fde2648926afe1ceed0d0710fa8ddaf0a",
            ),
            (
                false,
                "57e981f64bd97f179471154328d2c7c9202ce92fa5503814073aaff388c877f2",
            ),
        ] {
            let mut out = String::new();
            json_str(&mut out, &every, ascii);
            assert_eq!(format!("{:x}", Sha256::digest(&out)), want, "ascii {ascii}");
        }
        let mut out = String::new();
        json_str(&mut out, "a\"\\\n\u{1f}\u{7f}\u{e9}\u{1f600}", true);
        assert_eq!(out, r#""a\"\\\n\u001f\u007f\u00e9\ud83d\ude00""#);
    }

    #[test]
    fn spaces_match_cpython_for_every_character() {
        // [c for c in range(0x110000) if chr(c).isspace()]
        let python: Vec<u32> = [0x09..=0x0d, 0x1c..=0x20, 0x85..=0x85, 0xa0..=0xa0]
            .into_iter()
            .chain([0x1680..=0x1680, 0x2000..=0x200a, 0x2028..=0x2029])
            .chain([0x202f..=0x202f, 0x205f..=0x205f, 0x3000..=0x3000])
            .flatten()
            .collect();
        let ours: Vec<u32> = ('\0'..=char::MAX)
            .filter(|c| py_space(*c))
            .map(u32::from)
            .collect();
        assert_eq!(ours, python);
        assert_eq!(py_strip("\u{1c}\u{3000} a b \u{85}"), "a b");
    }
}
