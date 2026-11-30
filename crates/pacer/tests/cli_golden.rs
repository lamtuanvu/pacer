#![allow(clippy::unwrap_used)]
#[path = "support/golden.rs"]
mod golden;

#[test]
fn foundation_goldens() {
    golden::run_area(
        "foundation",
        include_str!("../../cli/tests/golden/cli/foundation.json"),
    );
}

#[test]
fn tasks_goldens() {
    golden::run_area(
        "tasks",
        include_str!("../../cli/tests/golden/cli/tasks.json"),
    );
}

#[test]
fn route_goldens() {
    golden::run_area(
        "route",
        include_str!("../../cli/tests/golden/cli/route.json"),
    );
}

#[test]
fn admin_reads_goldens() {
    golden::run_area(
        "admin_reads",
        include_str!("../../cli/tests/golden/cli/admin_reads.json"),
    );
}
