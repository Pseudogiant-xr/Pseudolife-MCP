//! Python's spelling of the text this client writes, compares and hashes.
//! Files, answers and audit rows were first written by Python, so these must
//! give CPython's bytes. Every command uses the ones here.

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
}
