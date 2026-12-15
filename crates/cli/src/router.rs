//! Matches argv to a table row, applies the role gate, parses the arguments and runs a native
//! verb. Rows that are not native are handed back (`Outcome::Pass`) so the caller keeps its
//! existing path for them.
use crate::{
    args::{self, Parse, Parsed},
    client,
    env::CliEnv,
    error::{CliError, code_name},
    exit, help, hooks,
    output::{self, Io},
    roles::{self, Gate},
    table::{Stage, Verb},
};
pub(crate) use pacer_cli_kit::invocation::execute;
pub use pacer_cli_kit::invocation::{Invocation, find};
use serde_json::json;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The command ran (or was refused); this is the exit code.
    Done(i32),
    /// Not a native verb: the caller hands it to the core, or reports it unavailable.
    Pass,
}

/// What `route` does with a word the table does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// Exit 2 with `unknown command`.
    Refuse,
    /// Let the caller's existing path answer (the core, while it exists).
    Pass,
}

fn print_error(io: &mut Io, verb: &Verb, error: &CliError, secrets: &[String], json: bool) {
    let message = output::redact(&error.message, secrets);
    let hint = error.hint.as_deref().map(|h| output::redact(h, secrets));
    if verb.json_errors && json {
        let mut body = json!({"code": code_name(error.code), "message": message});
        if let Some(hint) = hint.filter(|h| !h.is_empty()) {
            body["hint"] = json!(hint);
        }
        io.error_line(&json!({"error": body}).to_string());
        return;
    }
    let head = if verb.json_errors {
        format!("pacer {}: {message}", verb.path[0])
    } else {
        format!("pacer: {message}")
    };
    io.error_line(&head);
    if let Some(hint) = hint.filter(|h| !h.is_empty()) {
        io.error_line(&hint);
    }
}

fn usage_error(io: &mut Io, verb: &Verb, error: &args::UsageError, json: bool) {
    if verb.path == ["canvas"] {
        io.error_line(&format!("pacer: {}", error.problem));
        return;
    }
    if verb.json_errors && json {
        let body = json!({"error": {"code": "invalid_input", "message": error.problem, "hint": help::usage_body(verb).replacen("pacer ", "", 1)}});
        io.error_line(&body.to_string());
        return;
    }
    if !error.bare {
        io.error_line(&format!("pacer {}: {}", verb.name(), error.problem));
    }
    io.error_line(&help::usage_line(verb));
}

/// Whether this command line is a planner hook (silent, fail-open). `status` is one only with
/// `--hook`; its report and `--json` are ordinary commands.
fn is_hook_call(verb: &Verb, rest: &[String]) -> bool {
    verb.hook.is_some() && (verb.path != ["status"] || rest.iter().any(|a| a == "--hook"))
}

fn run_native(verb: &'static Verb, parsed: Parsed, env: &CliEnv, rest: &[String]) -> Outcome {
    let json = parsed.has("json");
    if is_hook_call(verb, rest) {
        return Outcome::Done(hooks::run_fail_open(verb, parsed, env));
    }
    let (mut io, result, secrets) = execute(verb, parsed, env, client::Options::default());
    let code = match result {
        Ok(code) => code,
        // The handler found the command is the core's: nothing was printed, nothing is flushed.
        Err(error) if error.pass_to_core => return Outcome::Pass,
        Err(error) => {
            print_error(&mut io, verb, &error, &secrets, json);
            error
                .exit
                .unwrap_or_else(|| exit::for_error(verb, error.code))
        }
    };
    Outcome::Done(match io.flush() {
        0 => code,
        failed => failed,
    })
}

/// Handles one command line. `args` excludes the program name.
pub fn route(table: &'static [Verb], args: &[String], env: &CliEnv, unknown: Unknown) -> Outcome {
    if let Some(code) = crate::verbs::messages::internal_wait(args) {
        return Outcome::Done(code);
    }
    let mut io = Io::default();
    let words: Vec<String> = match args.first().map(String::as_str) {
        None => vec!["status".into()],
        Some("--help" | "-h") => std::iter::once("help".to_owned())
            .chain(args[1..].iter().cloned())
            .collect(),
        Some(_) => args.to_vec(),
    };
    let Some((verb, rest)) = find(table, &words) else {
        if unknown == Unknown::Pass {
            return Outcome::Pass;
        }
        io.error_line(&format!(
            "pacer: unknown command \"{}\"",
            output::strip_controls(&words[0])
        ));
        io.error_line("Run: pacer help");
        io.flush();
        return Outcome::Done(exit::FAILURE);
    };
    if let Stage::Retired(hint) = verb.stage {
        io.error_line(&format!("pacer: {} was retired: {hint}", verb.name()));
        io.flush();
        return Outcome::Done(exit::FAILURE);
    }
    match roles::gate(env, verb, &rest) {
        Gate::Silent => return Outcome::Done(exit::OK),
        Gate::Refuse(message) if is_hook_call(verb, &rest) => {
            return Outcome::Done(hooks::fault(verb, env, message));
        }
        Gate::Refuse(message) => {
            io.error_line(message);
            io.flush();
            return Outcome::Done(exit::FAILURE);
        }
        Gate::Allow => {}
    }
    if verb.run.is_none() {
        // `pacer <verb> --help` is answered from the table even while the verb itself still runs
        // in the core, so the help text does not depend on which side runs the verb.
        if matches!(rest.as_slice(), [flag] if flag == "--help" || flag == "-h")
            && verb.stage == Stage::Core
            && !verb.hidden
            && verb.hook.is_none()
        {
            io.line(help::verb_help(verb).trim_end_matches('\n'));
            return Outcome::Done(io.flush());
        }
        return Outcome::Pass;
    }
    // Inspect waited-send results while retaining the core's caller identity and delivery.
    if verb.path == ["msg"]
        && env.core
        && let Some(json) = crate::verbs::messages::waited_send(&rest)
    {
        let code = match crate::verbs::messages::forward_wait(&rest, json, env, &mut io) {
            Ok(code) => code,
            Err(error) => {
                print_error(&mut io, verb, &error, &[], json);
                error.exit.unwrap_or(exit::FAILURE)
            }
        };
        return Outcome::Done(match io.flush() {
            0 => code,
            failed => failed,
        });
    }
    // S5.12 is still TypeScript-owned. Message coexistence also keeps the core
    // caller resolver and live delivery effects (grants, worktrees and receipts).
    if matches!(
        verb.path.first(),
        Some(&"run" | &"step" | &"workflow" | &"ask" | &"question" | &"msg" | &"tree")
    ) && env.core
    {
        return Outcome::Pass;
    }
    let json = rest.iter().any(|a| a == "--json");
    let parsed = if verb.path == ["canvas"] {
        crate::verbs::canvas::parse(&rest)
    } else {
        args::parse(verb, &rest)
    };
    match parsed {
        Parse::Help => {
            io.line(help::verb_help(verb).trim_end_matches('\n'));
            Outcome::Done(io.flush())
        }
        Parse::Usage(error) if is_hook_call(verb, &rest) => {
            Outcome::Done(hooks::fault(verb, env, &error.problem))
        }
        Parse::Usage(error) => {
            usage_error(&mut io, verb, &error, json);
            io.flush();
            Outcome::Done(exit::FAILURE)
        }
        Parse::Ok(parsed) => run_native(verb, parsed, env, &rest),
    }
}
