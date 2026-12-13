//! `pacer-stub-claude`: the protocol-speaking `claude` stub
//! (`pacer_acceptance::stubs::claude`). Tests put it on `PATH` as `claude`.
fn main() {
    std::process::exit(pacer_acceptance::stubs::claude::main());
}
