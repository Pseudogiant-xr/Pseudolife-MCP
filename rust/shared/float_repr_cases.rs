//! Recorded CPython float reprs, read by the daemon's and the client's tests
//! alike, so both programs are held to the same values.

/// Every recorded value with CPython's repr of it, then the same value with
/// the other sign.
pub fn cpython_reprs() -> Vec<(f64, String)> {
    let mut cases = Vec::new();
    for (table, rows) in [
        (
            include_str!("../shim/tests/cli_audit_float_repr.tsv"),
            5_358,
        ),
        (
            include_str!("../shim/src/cli/pairing/float_repr_ties.tsv"),
            2_298,
        ),
        (include_str!("float_repr_powers.tsv"), 2_098),
    ] {
        let before = cases.len();
        for line in table.lines().filter(|line| !line.starts_with('#')) {
            let (bits, repr) = line.split_once('\t').expect("bits TAB repr");
            let value = f64::from_bits(u64::from_str_radix(bits, 16).expect("hex bits"));
            let other = match repr.strip_prefix('-') {
                Some(positive) => positive.to_owned(),
                None => format!("-{repr}"),
            };
            cases.push((value, repr.to_owned()));
            cases.push((-value, other));
        }
        assert_eq!(cases.len() - before, 2 * rows, "rows in the table");
    }
    cases
}
