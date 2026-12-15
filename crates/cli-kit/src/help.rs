//! Usage and help text, generated from the table. Nothing here is hand-written except each row's
//! summary and its argument and flag help.
use crate::table::{Arg, Flag, Group, Kind, Stage, Syntax, Verb};

fn arg_usage(arg: &Arg) -> String {
    let dots = if arg.variadic { "..." } else { "" };
    if arg.required {
        format!("<{}{dots}>", arg.name)
    } else {
        format!("[{}{dots}]", arg.name)
    }
}

fn flag_usage(flag: &Flag) -> String {
    let body = if flag.kind == Kind::Bool {
        format!("--{}", flag.name)
    } else {
        format!("--{} {}", flag.name, flag.value)
    };
    if flag.required {
        body
    } else {
        format!("[{body}]")
    }
}

/// The part of the usage line after the verb path.
pub fn syntax(verb: &Verb) -> String {
    match verb.syntax {
        Syntax::Text(text) => text.to_owned(),
        Syntax::Table => verb
            .args
            .iter()
            .map(arg_usage)
            .chain(verb.flags.iter().map(flag_usage))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// `pacer <path> <syntax>`, without a trailing space.
pub fn usage_body(verb: &Verb) -> String {
    let syntax = syntax(verb);
    if syntax.is_empty() {
        format!("pacer {}", verb.name())
    } else {
        format!("pacer {} {syntax}", verb.name())
    }
}

pub fn usage_line(verb: &Verb) -> String {
    format!("usage: {}", usage_body(verb))
}

fn kind_hint(kind: Kind) -> String {
    match kind {
        Kind::Int { min, max } => format!(" ({min} to {max})"),
        Kind::Enum(choices) => format!(" ({})", choices.join("|")),
        _ => String::new(),
    }
}

/// `pacer <verb> --help`: usage, summary, one line per argument and flag, then the environment.
pub fn verb_help(verb: &Verb) -> String {
    let mut out = format!("{}\n\n{}\n", usage_line(verb), verb.summary);
    let mut lines: Vec<(String, &str)> = verb
        .args
        .iter()
        .map(|a| (arg_usage(a), a.help))
        .chain(verb.flags.iter().map(|f| {
            let head = if f.kind == Kind::Bool {
                format!("--{}", f.name)
            } else {
                format!("--{} {}", f.name, f.value)
            };
            (format!("{head}{}", kind_hint(f.kind)), f.help)
        }))
        .collect();
    if let Syntax::Text(_) = verb.syntax {
        lines.clear();
    }
    if !lines.is_empty() {
        out.push('\n');
        let width = lines.iter().map(|(head, _)| head.len()).max().unwrap_or(0);
        for (head, help) in lines {
            out.push_str(&format!("  {head:<width$}  {help}\n"));
        }
    }
    let used: Vec<&str> = match verb.path {
        ["pause"] | ["resume"] | ["use"] | ["strategy", ..] | ["project", ..] | ["api", ..] => {
            vec!["PACER_HOME", "PACER_PORT", "PACER_API"]
        }
        _ => Vec::new(),
    };
    if !used.is_empty() {
        out.push_str(&format!("\nEnvironment: {}\n", used.join(", ")));
    }
    out
}

const USAGE_WIDTH: usize = 56;

fn listed(verb: &Verb) -> bool {
    !verb.hidden && !matches!(verb.stage, Stage::Retired(_))
}

/// The top-level help: rows grouped in a fixed order, summaries aligned in one column, then the
/// JSON field lines the rows carry.
pub fn top_level(table: &[Verb]) -> String {
    let mut out = String::from("usage: pacer <command>\n");
    for group in Group::ALL {
        let rows: Vec<&Verb> = table
            .iter()
            .filter(|v| v.group == group && listed(v))
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{}\n", group.title()));
        for verb in rows {
            let body = usage_body(verb).replacen("pacer ", "", 1);
            if body.len() <= USAGE_WIDTH {
                out.push_str(&format!("  {body:<USAGE_WIDTH$}  {}\n", verb.summary));
            } else {
                out.push_str(&format!(
                    "  {body}\n  {:<USAGE_WIDTH$}  {}\n",
                    "", verb.summary
                ));
            }
        }
    }
    // Several rows (`tasks`, `wait`, `stop`, `retry`) carry the same line: print it once.
    let mut fields: Vec<&str> = Vec::new();
    for line in table.iter().flat_map(|v| v.json_fields.iter().copied()) {
        if !fields.contains(&line) {
            fields.push(line);
        }
    }
    if !fields.is_empty() {
        out.push_str("\nJSON:\n");
        for line in fields {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out
}

pub const DOCS_BEGIN: &str =
    "<!-- BEGIN generated verb list (crates/cli/tests/docs.rs; UPDATE_GOLDEN=1 rewrites it) -->";
pub const DOCS_END: &str = "<!-- END generated verb list -->";

/// The verb list `docs/cli.md` carries between its two marker comments: every listed verb with its
/// usage and summary in help order, then the retired verbs with their hints. A test regenerates
/// it from the table and fails on any difference.
pub fn docs_verb_list(table: &[Verb]) -> String {
    let mut out = String::new();
    for group in Group::ALL {
        let rows: Vec<&Verb> = table
            .iter()
            .filter(|v| v.group == group && listed(v))
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("**{}**\n\n", group.title()));
        for verb in rows {
            let body = usage_body(verb).replacen("pacer ", "", 1);
            out.push_str(&format!("- `{body}`: {}\n", verb.summary));
        }
        out.push('\n');
    }
    out.push_str("**Retired**\n\n");
    for verb in table.iter().filter(|v| !v.hidden) {
        if let Stage::Retired(hint) = verb.stage {
            out.push_str(&format!("- `{}`: {hint}\n", verb.name()));
        }
    }
    out
}
