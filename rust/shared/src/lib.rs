//! What the memory daemon and its client must do alike, written once.
//!
//! Only functions and tables belong here: no files, network, processes or
//! environment, and no `unsafe`. Two copies become one only when they give
//! the same result for every input a caller can pass. Where a program needs
//! a difference, both copies stay with their programs.
//!
//! The files beside `src/` are not part of this library: tests of both
//! programs, and code they still take in by path.
#![forbid(unsafe_code)]

/// Default flat band size and minimum capacity for a newly flattened bank.
pub const FLAT_MAX_ENTRIES: usize = 10_000;

pub mod claim_name;
pub mod float_repr;
pub mod py_repr;
pub mod secrets;
pub mod sqlstate;
pub mod unicode14;

#[cfg(test)]
#[path = "../float_repr_cases.rs"]
mod float_repr_cases;

#[cfg(test)]
mod tests {
    #[test]
    fn finite_floats_match_the_recorded_cpython_reprs() {
        for (value, want) in super::float_repr_cases::cpython_reprs() {
            assert_eq!(super::float_repr::finite_float(value).unwrap(), want);
        }
    }
}
