//! S5.12 has not landed. Keep the TypeScript command with the core on.
use crate::{
    error::CliError,
    router::Invocation,
    table::{Arg, Flag},
};
pub const ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::optional("args", "question command and arguments")
}];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("run", "<id>", "run"),
    Flag::valued("status", "<status>", "question status"),
    Flag::valued("suggested", "<text>", "suggested answer"),
    Flag::valued("reason", "<text>", "escalation reason"),
    Flag::valued("expect-rev", "<n>", "revision"),
];
pub fn question(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    if inv.env.core {
        return Err(CliError::pass_to_core());
    }
    // questionCmd catches ApiError and prints only its message, with exit 2,
    // including for --json. Do not turn this into a generic exit-69 command gap.
    inv.io
        .error_line("question operations are unavailable in this build (S5.12 is not built yet)");
    Ok(2)
}
