//! Matches argv to a table row, applies the role gate, parses the arguments and runs a native
//! verb. Rows that are not native are handed back (`Outcome::Pass`) so the caller keeps its
//! existing path for them.
use crate::{
    args::{self, Parse, Parsed},
    client::{self, Client},
    env::CliEnv,
    error::{CliError, code_name},
    exit, help, hooks,
    output::{self, Io},
    roles::{self, Gate},
    table::{Stage, Verb},
};
use serde_json::{Value, json};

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

/// One running command: its row, its arguments and the lazily opened client.
pub struct Invocation<'a> {
    pub verb: &'a Verb,
    pub args: Parsed,
    pub env: &'a CliEnv,
    pub io: &'a mut Io,
    /// Values to redact from any error this command prints.
    pub secrets: Vec<String>,
    options: client::Options,
    client: Option<Client>,
}

impl Invocation<'_> {
    /// Calls an operation through the client the choice rules select.
    pub fn call(&mut self, op: &str, params: Value) -> Result<Value, CliError> {
        let client = self.client_for(op)?;
        client.call(op, params)
    }

    pub fn client_for(&mut self, op: &str) -> Result<&Client, CliError> {
        if self.client.is_none() {
            let client = client::connect(self.env, op, self.options)?;
            for warning in &client.warnings {
                self.io.error_line(warning);
            }
            self.client = Some(client);
        }
        match self.client.as_ref() {
            Some(client) => Ok(client),
            None => Err(CliError::new(
                pacer_foundation::api::Code::Internal,
                "no client",
            )),
        }
    }
}

fn first_plain(rest: &[String]) -> Option<usize> {
    rest.iter().position(|a| !a.starts_with('-'))
}

/// The row for `args` and the arguments after its path. Longest path wins; flags may precede the
/// subcommand word unless the row says otherwise.
pub fn find<'t>(table: &'t [Verb], args: &[String]) -> Option<(&'t Verb, Vec<String>)> {
    let first = args.first()?;
    let rows: Vec<&Verb> = table.iter().filter(|v| v.path[0] == first).collect();
    if rows.is_empty() {
        return None;
    }
    let rest = &args[1..];
    let mut subs: Vec<&&Verb> = rows.iter().filter(|v| v.path.len() > 1).collect();
    // The longest path wins (`project strategy list` before `project strategy`).
    subs.sort_by_key(|v| std::cmp::Reverse(v.path.len()));
    if !subs.is_empty() {
        // An exact flag-shaped subcommand such as `api --stdio`.
        if let Some(row) = subs
            .iter()
            .find(|v| v.path[1].starts_with("--") && rest.first().is_some_and(|a| a == v.path[1]))
        {
            return Some((row, rest[1..].to_vec()));
        }
        // A row that takes its subcommand first (`run decide`, as the TypeScript role gate reads
        // it) matches only the first word; the others let flags come before it.
        for row in &subs {
            let index = if row.flags_before_sub {
                first_plain(rest)
            } else {
                (!rest.is_empty()).then_some(0)
            };
            let words = &row.path[1..];
            if let Some(i) = index
                && rest.len() >= i + words.len()
                && rest[i..i + words.len()]
                    .iter()
                    .zip(words)
                    .all(|(a, b)| a == b)
            {
                let mut after = rest.to_vec();
                after.drain(i..i + words.len());
                return Some((row, after));
            }
        }
    }
    rows.iter()
        .find(|v| v.path.len() == 1)
        .map(|row| (*row, rest.to_vec()))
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

/// Runs the handler of a native row; returns its output and exit code.
pub(crate) fn execute(
    verb: &'static Verb,
    parsed: Parsed,
    env: &CliEnv,
    options: client::Options,
) -> (Io, Result<i32, CliError>, Vec<String>) {
    let mut io = Io::default();
    let Some(run) = verb.run else {
        return (io, Ok(exit::FAILURE), Vec::new());
    };
    let mut invocation = Invocation {
        verb,
        args: parsed,
        env,
        io: &mut io,
        secrets: Vec::new(),
        options,
        client: None,
    };
    let result = run(&mut invocation);
    let secrets = std::mem::take(&mut invocation.secrets);
    (io, result, secrets)
}

fn run_native(verb: &'static Verb, parsed: Parsed, env: &CliEnv) -> Outcome {
    let json = parsed.has("json");
    if verb.hook.is_some() {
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
        Gate::Refuse(message) if verb.hook.is_some() => {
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
        Parse::Usage(error) if verb.hook.is_some() => {
            Outcome::Done(hooks::fault(verb, env, &error.problem))
        }
        Parse::Usage(error) => {
            usage_error(&mut io, verb, &error, json);
            io.flush();
            Outcome::Done(exit::FAILURE)
        }
        Parse::Ok(parsed) => run_native(verb, parsed, env),
    }
}
