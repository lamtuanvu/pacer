#![allow(clippy::unwrap_used)]
#[path = "support/golden.rs"]
mod golden;

#[test]
fn foundation_goldens() {
    golden::run_area("foundation");
}

#[test]
fn dashboard_goldens() {
    golden::run_area("dashboard");
}
