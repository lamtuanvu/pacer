use crate::{
    error::CliError,
    help,
    router::{Invocation, find},
    table::{Arg, Kind, VERBS},
};

pub const ARGS: &[Arg] = &[Arg {
    name: "command",
    kind: Kind::Str,
    required: false,
    variadic: true,
    help: "the command to describe",
}];

/// `pacer help`, `pacer --help`, `pacer -h`: the generated top-level help, exit 0. With a command
/// (`pacer help pause`) it is that command's help; a word the table does not know prints the
/// top-level help, as the TypeScript `help` ignored its arguments.
pub fn help(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let words = inv.args.positionals.clone();
    if let Some((verb, _)) = find(VERBS, &words)
        && !verb.hidden
        && !matches!(verb.stage, crate::table::Stage::Retired(_))
    {
        inv.io.line(help::verb_help(verb).trim_end_matches('\n'));
        return Ok(0);
    }
    inv.io.line(help::top_level().trim_end_matches('\n'));
    Ok(0)
}
