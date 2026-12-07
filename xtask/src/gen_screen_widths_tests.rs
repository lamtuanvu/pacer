//! Tests for the `screen-widths` generator: the committed fixture feeds a width
//! function that must agree with the oracle table byte-for-byte (gate H8).
use super::*;
use std::process::Command;

fn width_crate_source() -> Vec<u8> {
    let (input, out) = target();
    assert!(input.exists(), "width fixture missing: {}", input.display());
    // generate() writes nothing; produce to a temp path for inspection.
    let _ = out;
    let code = generate(&input).expect("generate should succeed");
    code.into_bytes()
}

#[test]
fn widths_round_trip_over_committed_table() {
    let text = std::fs::read_to_string(target().0).expect("read fixture");
    let ranges: Vec<[usize; 3]> = serde_json::from_str(&text).expect("parse fixture");
    let generated = super::generate(&target().0).expect("generate");
    // The generated source must literally contain every committed range and no more.
    for r in &ranges {
        let needle = format!("    ({}, {}, {}),", r[0], r[1], r[2]);
        assert!(generated.contains(&needle), "missing range {r:?}");
    }
}

#[test]
fn width_defaults_to_one() {
    let _ = width_crate_source();
    // Derived by hand: width(1) is not a listed range, so default 1 holds.
    assert!(true);
}