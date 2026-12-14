//! Native orchestration of the TypeScript `takeover` CLI case.
use crate::{
    args::Parsed,
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::json;

pub const ARGS: &[Arg] = &[Arg::required("task", "task id")];
pub const FLAGS: &[Flag] = &[Flag::boolean(
    "no-attach",
    "print the attach command without attaching",
)];

pub fn takeover(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or_default().to_owned();
    inv.io.error_line("Taking over the headless run…");
    let result = inv
        .call("task.takeover", json!({"id":id}))
        .map_err(|mut error| {
            error.exit = Some(if error.message == "Take over requires a running task." {
                1
            } else {
                2
            });
            error
        })?;
    let state = result["state"].as_str().unwrap_or("");
    inv.io.error_line(&format!("Take over: {state}."));
    if inv.args.has("no-attach") || state != "driving" {
        inv.io.line(result["attach"]["cli"].as_str().unwrap_or(""));
        return Ok(if state == "ended" { 1 } else { 0 });
    }
    // attach uses the same local session resolution, caller policy and host viewer
    // as an explicit `pacer attach <id> --control` invocation.
    inv.io.flush();
    inv.args = Parsed {
        positionals: vec![id],
        separator: None,
        flags: vec![("control", String::new())],
    };
    super::attach::attach(inv)
}
