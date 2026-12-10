//! `pacer api list|describe <op>|call <op>`: discover and invoke protocol v3 operations.
use crate::{
    caller_policy::{self, Policy},
    client::{Kind, PROTOCOL},
    error::CliError,
    output,
    router::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::api::Code;
use serde_json::{Map, Value, json};
use std::io::Read;

/// Largest parameter document, as `api call` has always accepted.
pub const MAX_PARAMS_BYTES: usize = 256 * 1024;

pub const NAME_ARG: &[Arg] = &[Arg::required("op", "operation name, for example task.list")];
const JSON: Flag = Flag::boolean("json", "print JSON");
pub const LIST_FLAGS: &[Flag] = &[
    JSON,
    Flag::valued(
        "prefix",
        "<prefix>",
        "only operations whose name starts with this",
    ),
    Flag::valued(
        "search",
        "<text>",
        "only operations whose name or description contains this",
    ),
];
pub const DESCRIBE_FLAGS: &[Flag] = &[JSON];
pub const CALL_FLAGS: &[Flag] = &[
    JSON,
    Flag::valued("params", "<json>", "parameters as a JSON object"),
    Flag::path(
        "params-file",
        "<path|->",
        "read the parameters from a file, or standard input for -",
    ),
];

fn read_params_file(path: &str) -> Result<String, CliError> {
    let too_large = || CliError::new(Code::TooLarge, "Parameters exceed 256 KiB");
    let mut bytes = Vec::new();
    let limit = (MAX_PARAMS_BYTES + 1) as u64;
    if path == "-" {
        std::io::stdin()
            .lock()
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| too_large())?;
    } else {
        let file = std::fs::File::open(path)
            .map_err(|_| CliError::invalid("Cannot read parameter file"))?;
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| CliError::invalid("Cannot read parameter file"))?;
    }
    if bytes.len() > MAX_PARAMS_BYTES {
        return Err(too_large());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 128
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

fn name_of(inv: &Invocation<'_>) -> Result<String, CliError> {
    let name = inv.args.pos(0).unwrap_or_default();
    if !valid_name(name) {
        return Err(
            CliError::invalid("An operation name is required").hint("Use pacer api list --json")
        );
    }
    Ok(name.to_owned())
}

/// The parameters, and whether they were read from standard input (which cannot be read twice).
fn parameters(inv: &mut Invocation<'_>) -> Result<(Map<String, Value>, bool), CliError> {
    let inline = inv.args.flag("params").map(str::to_owned);
    let file = inv.args.flag("params-file").map(str::to_owned);
    if inline.is_some() && file.is_some() {
        return Err(CliError::invalid("Use only one parameter source"));
    }
    let from_stdin = file.as_deref() == Some("-");
    let Some(text) = (match (inline, file) {
        (Some(text), _) => Some(text),
        (None, Some(path)) => Some(read_params_file(&path)?),
        (None, None) => None,
    }) else {
        return Ok((Map::new(), false));
    };
    if text.len() > MAX_PARAMS_BYTES {
        return Err(CliError::new(Code::TooLarge, "Parameters exceed 256 KiB"));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| CliError::invalid("Parameters must be valid JSON"))?;
    let Value::Object(map) = value else {
        return Err(CliError::invalid("Parameters must be a JSON object"));
    };
    inv.secrets = output::secrets(&Value::Object(map.clone()));
    Ok((map, from_stdin))
}

fn run(inv: &mut Invocation<'_>, action: &str) -> Result<i32, CliError> {
    let json_out = inv.args.has("json");
    let name = if action == "list" {
        None
    } else {
        Some(name_of(inv)?)
    };
    let (params, from_stdin) = if action == "call" {
        parameters(inv)?
    } else {
        (Map::new(), false)
    };
    let op = match (&name, action) {
        (Some(name), "call") => name.clone(),
        _ => format!("api.{action}"),
    };
    if action == "call" {
        // The caller policy runs before any connection or token read.
        let cwd = std::env::current_dir().unwrap_or_default();
        let policy = caller_policy::check(inv.env, &op, &params, &cwd)?;
        // An operation only the core answers: with the core on, it answers `api call` as it
        // always did, when it is the core's to decide or when no service is running.
        let core_only = inv.env.core
            && pacer_server::native::registry("").get(&op).is_none()
            && (policy == Policy::Core || inv.client_for(&op)?.kind() == Kind::InProcess);
        if core_only {
            if from_stdin {
                return Err(CliError::invalid(
                    "--params-file - cannot be handed to the core; pass --params or a file",
                ));
            }
            return Err(CliError::pass_to_core());
        }
        if policy == Policy::Core {
            return Err(CliError::pass_to_core());
        }
    }
    let args: Value = match action {
        "describe" => json!({"name": name}),
        "list" => {
            let mut map = Map::new();
            for key in ["prefix", "search"] {
                if let Some(value) = inv.args.flag(key) {
                    map.insert(key.into(), json!(value));
                }
            }
            Value::Object(map)
        }
        _ => Value::Object(params),
    };
    let core = inv.env.core;
    let client = inv.client_for(&op)?;
    let in_process = client.kind() == Kind::InProcess;
    let hello = client.hello()?;
    if !hello.protocol.starts_with(PROTOCOL) || !hello.ops.contains(&op) {
        return Err(CliError::new(
            Code::UnknownOp,
            "The selected service does not support this operation",
        )
        .hint("Use pacer api list --json; upgrade the service if discovery is unavailable."));
    }
    let mut result = client.call(&op, args)?;
    // In-process without the core, `api list` shows only what `api call` can serve here.
    if action == "list"
        && in_process
        && !core
        && let Some(ops) = result.get_mut("ops").and_then(Value::as_array_mut)
    {
        ops.retain(|op| {
            op.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| hello.ops.iter().any(|served| served == name))
        });
    }
    let out = if json_out {
        json!({ "result": result }).to_string()
    } else if action == "list" {
        result
            .get("ops")
            .and_then(Value::as_array)
            .map(|ops| {
                ops.iter()
                    .map(|op| {
                        let text = |key| op.get(key).and_then(Value::as_str).unwrap_or_default();
                        format!("{}\t{}", text("name"), text("description"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    } else {
        serde_json::to_string_pretty(&result).unwrap_or_default()
    };
    // `api list` with no operations prints nothing, as the TypeScript command does.
    if !out.is_empty() || json_out {
        inv.io.line(&out);
    }
    Ok(0)
}

pub fn list(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    run(inv, "list")
}
pub fn describe(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    run(inv, "describe")
}
pub fn call(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    run(inv, "call")
}

/// `pacer api` alone, or with a word that is not a subcommand: the usage, exit 2.
pub fn usage(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.error_line(&crate::help::usage_line(inv.verb));
    Ok(2)
}
