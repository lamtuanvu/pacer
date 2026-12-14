//! Command context, table lookup and native handler invocation.
use crate::{
    args::Parsed,
    client::{self, Client},
    env::CliEnv,
    error::CliError,
    exit,
    output::Io,
    table::Verb,
};
use serde_json::Value;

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

/// Runs the handler of a native row; returns its output and exit code.
pub fn execute(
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
