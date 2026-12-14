//! `pacer attach <task|terminal>`: the native session viewer (`src/cli.ts` `attach`).
//!
//! Without `--open` it attaches this terminal to the run's session socket, or replays the
//! recording when the session has ended or `--replay` is given. The recording is read from the
//! run directory, so a replay needs no service. With `--open [terminal|tmux]` it asks the service
//! (`task.attach`) to open a viewer in the terminal app or a tmux split, and prints the copyable
//! command when it cannot.
//!
//! Session protocol 1.2 only: every attached terminal that is not read-only types, so `--control`
//! and `--force` are accepted for old scripts and change nothing. The Orca target is gone.
use crate::{
    client,
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag, Kind},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    ctx::unix_now,
};
use pacer_session_host::attach::journal;
use pacer_session_host::attach::{AttachOptions, HandBack, attach_session};
use serde_json::json;
use std::sync::Arc;

pub const ARGS: &[Arg] = &[
    Arg::required("task", "task id, or a terminal id"),
    Arg::optional("target", "with --open: terminal (default) or tmux"),
];

pub const FLAGS: &[Flag] = &[
    Flag::boolean("read-only", "watch without typing"),
    Flag::boolean(
        "control",
        "accepted for old scripts; every viewer types (session 1.2)",
    ),
    Flag::boolean(
        "force",
        "accepted for old scripts; every viewer types (session 1.2)",
    ),
    Flag::boolean("replay", "replay the recording instead of attaching"),
    Flag {
        name: "attempt",
        kind: Kind::Int {
            min: 1,
            max: 9_007_199_254_740_991,
        },
        repeatable: false,
        required: false,
        value: "<n>",
        help: "attach to this attempt's recording",
    },
    Flag::boolean("open", "open a viewer in the terminal app or tmux instead"),
];

const OPEN_TARGETS: [&str; 2] = ["terminal", "tmux"];

pub fn attach(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let positionals = inv.args.positionals.clone();
    if inv.args.has("open") {
        return open(inv, &positionals);
    }
    if positionals.len() > 1 {
        return Err(CliError::invalid(format!(
            "unexpected argument {}",
            positionals[1]
        )));
    }
    let id = positionals.first().cloned().unwrap_or_default();
    let attempt = inv
        .args
        .flag("attempt")
        .map(|n| n.parse::<u64>())
        .transpose()
        .map_err(|_| CliError::invalid("--attempt requires a positive integer"))?;
    let ctx = Ctx::with(
        inv.env.home.clone(),
        inv.env.pacer_home.clone(),
        inv.env.vars.clone(),
        unix_now(),
    );
    let journal_dir =
        journal::directory(&ctx, &id, attempt).map_err(|error| failed(error.into()))?;
    let dir = match journal_dir {
        Some(dir) => dir,
        None => pacer_sessions::dirs::attach_directory(&ctx, &id, attempt)
            .map_err(|error| failed(error.into()))?,
    };
    let journal_view = journal::available(&dir);
    if journal_view && inv.args.has("control") {
        // Preserve TS's refusal to control an attempt that has no PTY recording.
        return Err(failed(
            CoreError::new(Code::InvalidInput, journal::NO_PTY).into(),
        ));
    }
    let env = inv.env.clone();
    let task = id.clone();
    let hand_back = HandBack(Arc::new(move |_by: &str| {
        client::connect(&env, "task.hand_back", client::Options::default())
            .and_then(|client| client.call("task.hand_back", json!({"id": task})))
            .map(|_| ())
            .map_err(|error| error.message)
    }));
    let options = AttachOptions {
        replay: inv.args.has("replay"),
        attempt,
        read_only: inv.args.has("read-only")
            || crate::caller_policy::executor_session(
                inv.env,
                &std::env::current_dir().unwrap_or_default(),
            ),
        hand_back: Some(hand_back),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| failed(CliError::new(Code::Internal, error.to_string())))?;
    if journal_view {
        return runtime
            .block_on(journal::attach(
                &ctx,
                &id,
                &dir,
                options.replay,
                &mut std::io::stdout(),
            ))
            .map_err(|error| failed(CoreError::new(Code::Unavailable, error.to_string()).into()));
    }
    let result = runtime.block_on(attach_session(&dir, options, &format!("pacer {id}")));
    // The stdin helper can remain blocked after a remote exit or a signal. The
    // session future has already dropped its terminal guard before this call.
    runtime.shutdown_background();
    result.map_err(|error| failed(CoreError::new(Code::Unavailable, error.to_string()).into()))
}

/// `src/cli.ts` `attach`: every failure (unknown task, no recording, a refused or broken
/// session, an open that cannot reach the service) exits 2.
fn failed(mut error: CliError) -> CliError {
    error.exit = Some(2);
    error
}

/// `--open [terminal|tmux]`, with the target before or after the id.
fn open(inv: &mut Invocation<'_>, positionals: &[String]) -> Result<i32, CliError> {
    let (id, target) = match positionals {
        [id] => (id.clone(), "terminal".to_owned()),
        [a, b] if OPEN_TARGETS.contains(&b.as_str()) || b == "orca" => (a.clone(), b.clone()),
        [a, b] if OPEN_TARGETS.contains(&a.as_str()) || a == "orca" => (b.clone(), a.clone()),
        _ => return Err(CliError::invalid("--open requires terminal or tmux")),
    };
    if !OPEN_TARGETS.contains(&target.as_str()) {
        return Err(CliError::invalid("--open requires terminal or tmux"));
    }
    let result = inv
        .call("task.attach", json!({"id": id, "target": target}))
        .map_err(failed)?;
    if result["opened"] == true {
        inv.io.line("Opened task session.");
    } else {
        inv.io
            .line(result["command"].as_str().unwrap_or("pacer attach"));
    }
    Ok(0)
}
