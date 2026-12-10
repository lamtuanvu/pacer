use crate::{error::CliError, help, router::Invocation};

/// `pacer help`, `pacer --help`, `pacer -h`: the generated top-level help, exit 0.
pub fn help(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.line(help::top_level().trim_end_matches('\n'));
    Ok(0)
}
