use crate::{
    VERBS,
    error::CliError,
    help,
    invocation::{Invocation, find},
    table::{Arg, Kind},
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
    // A hidden family root (`strategy`, `project`) is described by its usage line, as
    // `pacer strategy --help` does; other hidden and retired rows are not.
    if let Some((verb, _)) = find(VERBS, &words)
        && !matches!(verb.stage, crate::table::Stage::Retired(_))
        && (!verb.hidden || verb.is_family_root(VERBS))
    {
        inv.io.line(help::verb_help(verb).trim_end_matches('\n'));
        return Ok(0);
    }
    inv.io.line(help::top_level(VERBS).trim_end_matches('\n'));
    Ok(0)
}

/// `pacer task` alone or with a word that is not `request-review`: the whole usage on stderr and
/// exit 2, as the TypeScript CLI printed its `USAGE` for it.
pub fn whole_usage(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io
        .error_line(help::top_level(VERBS).trim_end_matches('\n'));
    Ok(2)
}
