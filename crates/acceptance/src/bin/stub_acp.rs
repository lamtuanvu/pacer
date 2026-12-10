//! `pacer-stub-acp`: the protocol-speaking `opencode acp` / `grok agent
//! stdio` stub (`pacer_acceptance::stubs::acp`). Tests put it on `PATH` as
//! `opencode` and `grok`.
fn main() {
    std::process::exit(pacer_acceptance::stubs::acp::main());
}
