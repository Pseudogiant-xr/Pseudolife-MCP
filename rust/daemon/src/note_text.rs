//! A note's text, with the words a search counts in it kept beside it.
//!
//! The text cannot change once it is here: the fields are private and
//! nothing in this file hands out a way to write to them. A corrected note
//! is a new `NoteText`, whose words are worked out again, so the words
//! beside a text are always its own and nothing has to clear them.

use crate::search::bm25_words;
use std::cmp::Ordering;
use std::ops::Deref;
use std::sync::OnceLock;

#[derive(Default)]
pub struct NoteText {
    text: String,
    /// Worked out by the first search that ranks the note.
    words: OnceLock<Words>,
}

struct Words {
    /// How many words the text has, repeats included.
    total: usize,
    /// Each word once, sorted as in lower case.
    distinct: Box<[Word]>,
}

/// A word by where it first stands in the text, so no word is stored twice.
/// PostgreSQL holds a text under 1 GB, so the positions fit.
struct Word {
    start: u32,
    len: u32,
    count: u32,
}

/// Orders two words as if both were in lower case.
fn cmp_lower(a: &str, b: &str) -> Ordering {
    let lower = |s| str::bytes(s).map(|b| b.to_ascii_lowercase());
    lower(a).cmp(lower(b))
}

impl Words {
    fn of(text: &str) -> Words {
        #[cfg(test)]
        tests::SPLITS.with(|n| n.set(n.get() + 1));
        let mut found: Vec<_> = bm25_words(text).collect();
        found.sort_by(|a, b| cmp_lower(a.as_str(), b.as_str()));
        Words {
            total: found.len(),
            distinct: found
                .chunk_by(|a, b| a.as_str().eq_ignore_ascii_case(b.as_str()))
                .map(|same| Word {
                    start: same[0].start() as u32,
                    len: same[0].len() as u32,
                    count: same.len() as u32,
                })
                .collect(),
        }
    }
}

impl NoteText {
    fn words(&self) -> &Words {
        self.words.get_or_init(|| Words::of(&self.text))
    }

    /// How many words the text has, repeats included.
    pub fn word_total(&self) -> usize {
        self.words().total
    }

    /// Which of `asked` the text has, as `(index in asked, times)`. `asked`
    /// is in lower case, sorted and without repeats.
    pub fn count_words(&self, asked: &[&str]) -> Vec<(usize, u32)> {
        let held = &self.words().distinct;
        let word = |w: &Word| &self.text[w.start as usize..][..w.len as usize];
        // Walk the shorter side: a question can be longer than the note.
        if asked.len() <= held.len() {
            let find = |a: &str| held.binary_search_by(|w| cmp_lower(word(w), a)).ok();
            let found = asked.iter().enumerate();
            found
                .filter_map(|(i, a)| Some((i, held[find(a)?].count)))
                .collect()
        } else {
            let find = |w: &Word| asked.binary_search_by(|a| cmp_lower(a, word(w))).ok();
            held.iter()
                .filter_map(|w| Some((find(w)?, w.count)))
                .collect()
        }
    }
}

impl From<String> for NoteText {
    fn from(text: String) -> NoteText {
        NoteText {
            text,
            words: OnceLock::new(),
        }
    }
}

impl From<&str> for NoteText {
    fn from(text: &str) -> NoteText {
        text.to_string().into()
    }
}

/// Reads as the `String` it holds. There is no `Clone`, so `.clone()` gives
/// that `String`.
impl Deref for NoteText {
    type Target = String;
    fn deref(&self) -> &String {
        &self.text
    }
}

impl AsRef<str> for NoteText {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl<T: AsRef<str> + ?Sized> PartialEq<T> for NoteText {
    fn eq(&self, other: &T) -> bool {
        self.text == other.as_ref()
    }
}

impl serde::Serialize for NoteText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::ops::DerefMut;

    thread_local! {
        /// How many texts this thread has split into words.
        pub(crate) static SPLITS: Cell<usize> = const { Cell::new(0) };
    }

    /// Stops compiling, as an ambiguous call, once a `NoteText` can be
    /// written through.
    #[test]
    fn a_text_cannot_be_written_through() {
        trait Never<Because> {
            fn holds() {}
        }
        struct Dereferences;
        struct AsString;
        struct AsStr;
        impl<T> Never<()> for T {}
        impl<T: DerefMut> Never<Dereferences> for T {}
        impl<T: AsMut<String>> Never<AsString> for T {}
        impl<T: AsMut<str>> Never<AsStr> for T {}
        <NoteText as Never<_>>::holds();
    }

    /// The rest of the promise is this file's own: no field another module
    /// can reach, and nothing that takes or gives a text to write to.
    #[test]
    fn this_file_gives_no_way_to_change_a_text() {
        let (code, _) = include_str!("note_text.rs")
            .split_once("mod tests {")
            .unwrap();
        assert!(!code.contains(concat!("&", "mut")));
        let (_, fields) = code.split_once("pub struct NoteText {").unwrap();
        let (fields, _) = fields.split_once("\n}").unwrap();
        assert!(fields.contains("text: String,") && !fields.contains("pub"));
    }

    #[test]
    fn each_word_is_kept_once_with_its_count() {
        let text = NoteText::from("Zeta the zeta_b ZETA v1.2 _ zeta. A9 \u{0663}");
        assert_eq!(text.word_total(), 7);
        let kept: Vec<(&str, u32)> = (text.words().distinct.iter())
            .map(|w| (&text[w.start as usize..][..w.len as usize], w.count))
            .collect();
        assert_eq!(
            kept,
            [
                ("A9", 1),
                ("v1.2", 1),
                ("Zeta", 3),
                ("zeta_b", 1),
                ("\u{0663}", 1)
            ]
        );
        // Looked up from either side: the shorter question, then the longer.
        assert_eq!(text.count_words(&["nope", "zeta"]), [(1, 3)]);
        let long = ["a", "a9", "b", "the", "v1", "v1.2", "zeta", "zeta_c"];
        assert_eq!(text.count_words(&long), [(1, 1), (5, 1), (6, 3)]);
        assert!(
            NoteText::from("the \u{2014} is")
                .count_words(&long)
                .is_empty()
        );
    }
}
