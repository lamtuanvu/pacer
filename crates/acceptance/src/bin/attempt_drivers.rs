//! A `pacer` stand-in carrying only the attempt plumbing and the protocol
//! drivers (`pacer_agents::registry`). Test builds only (`test-seams`).
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.split_first() {
        Some((cmd, rest)) => pacer_exec::wrapper::main(cmd, rest, &pacer_agents::registry()),
        None => 2,
    };
    std::process::exit(code);
}
