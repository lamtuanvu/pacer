//! `pacer pause <for>` and `pacer resume`.
use crate::{error::CliError, invocation::Invocation, table::Arg};
use serde_json::json;

pub const PAUSE_ARGS: &[Arg] = &[Arg::required("for", "how long to pause, for example 30m")];

pub fn pause(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let duration = inv.args.pos(0).unwrap_or_default().to_owned();
    let result = inv.call("delegation.pause", json!({"for": duration}))?;
    inv.io.line(&result.to_string());
    Ok(0)
}

pub fn resume(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = inv.call("delegation.resume", json!({}))?;
    inv.io.line(&result.to_string());
    Ok(0)
}
