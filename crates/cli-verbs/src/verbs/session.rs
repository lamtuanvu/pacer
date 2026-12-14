//! Interactive session commands, ported from `commands/session.ts`.
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::json;

pub const ARGS: &[Arg] = &[Arg {
    name: "command",
    required: false,
    variadic: true,
    ..Arg::optional("command", "start, end, resume or io")
}];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("repo", "<path>", "repository"),
    Flag::valued("executor", "<id>", "interactive executor"),
    Flag::valued("base", "<ref>", "worktree base"),
    Flag::valued("checkout", "<path>", "existing checkout"),
    Flag {
        repeatable: true,
        ..Flag::path("attach", "<path>", "attach a file")
    },
    Flag::boolean("control", "acquire control"),
    Flag::boolean("force", "force control"),
    Flag::valued("from", "<offset>", "output offset"),
    Flag::valued("timeout", "<seconds>", "observation timeout"),
];

pub fn session(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    if inv.args.pos(0) == Some("io") {
        return super::session::io::run(inv);
    }
    let result = run(inv);
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            inv.io
                .error_line(&format!("pacer session: {}", error.message));
            Ok(2)
        }
    }
}

fn run(inv: &mut Invocation<'_>) -> Result<(), CliError> {
    let command = inv.args.pos(0).unwrap_or("").to_owned();
    if !["start", "end", "resume"].contains(&command.as_str()) {
        return Err(CliError::invalid("usage: pacer session start|end|resume"));
    }
    for flag in ["control", "force", "from", "timeout"] {
        if inv.args.has(flag) {
            return Err(CliError::invalid(format!(
                "Unknown session argument: --{flag}. Put the initial prompt after --."
            )));
        }
    }
    if inv.args.has("base") && inv.args.has("checkout") {
        return Err(CliError::invalid(
            "--base and --checkout are mutually exclusive",
        ));
    }
    if command != "end" {
        let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
        crate::caller_policy::check(
            inv.env,
            if command == "start" {
                "session.create"
            } else {
                "session.resume"
            },
            &serde_json::Map::new(),
            Some(&cwd),
        )?;
    }
    let result = if command == "start" {
        if inv.args.separator != Some(1) {
            return Err(CliError::invalid("Put your request after --"));
        }
        let request = inv.args.positionals[1..].join(" ");
        if request.trim().is_empty() {
            return Err(CliError::invalid("Put your request after --"));
        }
        let repo = inv.args.flag("repo").map(str::to_owned).unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let prepared = inv.call("session.prepare", json!({"repo":repo}))?;
        let wanted = inv.args.flag("executor");
        let executor = prepared["executors"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|e| wanted.map_or(e["available"] == true, |id| e["id"] == id))
            })
            .ok_or_else(|| CliError::invalid("No interactive executor is ready"))?;
        if executor["available"] != true {
            return Err(CliError::invalid(
                executor["reason"]
                    .as_str()
                    .unwrap_or("No interactive executor is ready"),
            ));
        }
        let executor = executor["id"].clone();
        let draft = inv.call("session.draft.create", json!({}))?;
        let mut attachments = Vec::new();
        let batch = uuid::Uuid::new_v4().to_string();
        for file in inv.args.all("attach") {
            attachments.push(
                super::attachment::upload(
                    inv.env,
                    draft["id"].as_str().unwrap_or(""),
                    file,
                    &batch,
                )?["id"]
                    .clone(),
            );
        }
        let workspace = if let Some(path) = inv.args.flag("checkout") {
            json!({"mode":"current","path":path})
        } else {
            json!({"mode":"new", "base":inv.args.flag("base").map(|s| json!(s)).unwrap_or(prepared["base"].clone())})
        };
        inv.call("session.create", json!({"request_id":uuid::Uuid::new_v4().to_string(),"draftId":draft["id"],"request":request,"repo":repo,"executor":executor,"workspace":workspace,"attachments":attachments}))?
    } else {
        let end = inv.args.separator.unwrap_or(inv.args.positionals.len());
        if end != 2 {
            return Err(CliError::invalid("A session ID is required"));
        }
        let id = inv.args.pos(1).unwrap_or("").to_owned();
        let task = inv.call("task.get", json!({"id":id}))?;
        inv.call(
            &format!("session.{command}"),
            json!({"id":id,"expect_rev":task["rev"]}),
        )?
    };
    if inv.args.has("json") {
        inv.io.line(
            &serde_json::to_string_pretty(&result).map_err(|e| CliError::invalid(e.to_string()))?,
        );
    } else {
        let id = result["task_id"]
            .as_str()
            .or(result["id"].as_str())
            .or(inv.args.pos(1))
            .unwrap_or("undefined");
        inv.io.line(&if command == "end" {
            format!("Session {id} ended.")
        } else {
            format!("Session {id} started.\nRun: pacer attach {id} --control")
        });
    }
    Ok(())
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
#[path = "session_io.rs"]
mod io;
