//! The client's old copies against the library, before they go: the same
//! answer for every input a caller can pass.
use pseudolife_shared::py_repr::{printable, repr, repr_points};

/// Each code point alone, between letters, and with each choice of quotes,
/// because the quote around a text depends on all of it.
fn around(point: u32) -> [Vec<u32>; 5] {
    [
        vec![point],
        vec![0x61, point, 0x62],
        vec![point, 0x27],
        vec![point, 0x22],
        vec![0x27, point, 0x22],
    ]
}

#[test]
fn repr_of_every_character() {
    let mut count = 0usize;
    for c in '\0'..=char::MAX {
        assert_eq!(super::pairing::printable(c), printable(c), "{c:?}");
        for points in around(c.into()) {
            let text: String = points.iter().map(|p| char::from_u32(*p).unwrap()).collect();
            assert_eq!(super::mode_repr(&text), repr(&text), "{text:?}");
            count += 1;
        }
    }
    println!("COMPARED {count} texts");
    assert_eq!(count, (0x110000 - 0x800) * 5);
}

#[test]
fn repr_of_every_code_unit_pair_a_json_text_can_hold() {
    let mut count = 0usize;
    for point in 0u32..0x110000 {
        for points in around(point) {
            let mut units = Vec::new();
            for p in &points {
                match char::from_u32(*p) {
                    Some(c) => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
                    None => units.push(*p as u16),
                }
            }
            let mut old = String::new();
            super::pyjson::str_repr(&units, &mut old);
            assert_eq!(old, repr_points(points.iter().copied()), "{points:x?}");
            count += 1;
        }
    }
    println!("COMPARED {count} texts");
    assert_eq!(count, 0x110000 * 5);
}
