use std::ffi::OsStr;

#[cfg(windows)]
fn points(value: &OsStr) -> Vec<u32> {
    use std::os::windows::ffi::OsStrExt;
    char::decode_utf16(value.encode_wide())
        .map(|value| value.map_or_else(|error| u32::from(error.unpaired_surrogate()), |c| c as u32))
        .collect()
}
#[cfg(unix)]
fn points(value: &OsStr) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = value.as_bytes();
    let mut points = Vec::new();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                points.extend(text.chars().map(|c| c as u32));
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                points.extend(
                    std::str::from_utf8(&bytes[..valid])
                        .unwrap()
                        .chars()
                        .map(|c| c as u32),
                );
                bytes = &bytes[valid..];
                let rejected = error.error_len().unwrap_or(bytes.len());
                points.extend(
                    bytes[..rejected]
                        .iter()
                        .map(|byte| 0xdc00 + u32::from(*byte)),
                );
                bytes = &bytes[rejected..];
            }
        }
    }
    points
}

/// Python's `repr()` of an argument, which may hold bytes that are not text.
pub fn python_repr(value: &OsStr) -> String {
    pseudolife_shared::py_repr::repr_points(points(value).into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_repr_preserves_quotes_printable_unicode_and_control_escapes() {
        assert_eq!(python_repr(OsStr::new("a'b")), "\"a'b\"");
        assert_eq!(python_repr(OsStr::new("a'\"b")), "'a\\'\"b'");
        assert_eq!(
            python_repr(OsStr::new("é\\\n\t\r\u{1c}\u{a0}\u{378}")),
            "'é\\\\\\n\\t\\r\\x1c\\xa0\\u0378'"
        );
    }
}
