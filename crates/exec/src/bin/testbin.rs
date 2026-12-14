//! A stand-in for `pacer` carrying only the attempt plumbing and the fake
//! driver, so this crate's tests run the real wrapper without the whole CLI.
//! Test builds only (`test-seams`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.split_first() {
        Some((cmd, rest)) => {
            pacer_exec::wrapper::main(cmd, rest, &pacer_exec::driver::Drivers::builtin())
        }
        None => 2,
    };
    std::process::exit(code);
}
