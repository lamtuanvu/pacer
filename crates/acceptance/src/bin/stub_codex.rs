//! `pacer-stub-codex`: the protocol-speaking `codex app-server` stub
//! (`pacer_acceptance::stubs::codex`). Tests put it on `PATH` as `codex`.
fn main() {
    std::process::exit(pacer_acceptance::stubs::codex::main());
}
