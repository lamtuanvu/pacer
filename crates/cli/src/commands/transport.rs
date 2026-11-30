//! Transport commands: `serve` usage/help parity and `api --stdio` usage.
//!
//! The exact native forms stay in `dispatch.rs`; this module owns the lenient
//! forms that the core used to answer (`src/cli.ts:867-910`).

use super::Env;
use crate::{
    args::parse_flags,
    core_exec::child_env,
    output::{CmdResult, emit},
};
use pacer_cli_render::usage::SERVE_HELP;
use std::path::Path;

const INTERNAL_REFUSAL: &str = "pacer serve --internal requires its credential in the secrets frame on stdin (PACER_CORE_SECRETS=stdin/1); start it through the pacer front door";

pub fn serve_help() -> i32 {
    emit(&CmdResult::ok(SERVE_HELP))
}

pub fn serve_internal_refusal() -> i32 {
    emit(&CmdResult::fail(2, INTERNAL_REFUSAL))
}

/// `--help` and `--internal` are answered here; a parseable port runs the
/// service exactly like the exact form in `dispatch.rs`. `None` means the
/// caller should fall through to the core (unsupported flag shapes).
pub fn serve(
    args: &[String],
    env: &Env,
    core: &[String],
    exe: &Path,
    version: &str,
) -> Option<i32> {
    let rest = &args[1..];
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Some(serve_help());
    }
    let parsed = parse_flags(rest, &["internal"]);
    if parsed.opts.contains("internal") {
        return Some(serve_internal_refusal());
    }
    let value = parsed
        .str("port")
        .or_else(|| env.get("PACER_PORT").map(String::as_str))
        .unwrap_or("4317");
    let Ok(port) = value.parse::<u16>() else {
        return Some(emit(&CmdResult::fail(
            2,
            format!("pacer: invalid serve port: {value}"),
        )));
    };
    let mut service_argv = vec![exe.to_string_lossy().into_owned()];
    service_argv.extend_from_slice(args);
    let child = child_env(env, exe);
    Some(pacer_server::run_serve_blocking(
        core.to_vec(),
        child,
        port,
        version,
        service_argv,
    ))
}

/// `pacer api --stdio <extra>` is a usage error; bare `--stdio` stays native.
pub fn api_stdio(args: &[String]) -> Option<i32> {
    if args.len() != 1 {
        return Some(emit(&CmdResult::fail(2, "usage: pacer api --stdio")));
    }
    None
}
