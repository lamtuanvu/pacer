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

#[test]
fn dispatch_goldens() {
    golden::run_area(
        "dispatch",
        include_str!("../../cli/tests/golden/cli/dispatch.json"),
    );
}

#[test]
fn clients_goldens() {
    golden::run_area(
        "clients",
        include_str!("../../cli/tests/golden/cli/clients.json"),
    );
}

#[test]
fn hooks_goldens() {
    golden::run_area(
        "hooks",
        include_str!("../../cli/tests/golden/cli/hooks.json"),
    );
}

#[test]
fn msg_goldens() {
    golden::run_area(
        "msg",
        include_str!("../../cli/tests/golden/cli/msg.json"),
    );
}
