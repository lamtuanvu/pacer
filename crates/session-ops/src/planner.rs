//! Native planner terminal (`strategy.build`'s terminal effect, `src/strategy/launcher.ts`
//! `strategyArgv` and the `strategy_terminal` setup effect).
//!
//! The planner is the person's own session with their agent, so it asks for the agent's normal
//! permissions (blocker B9): no argument here skips a permission prompt, trusts a workspace or
//! lifts a sandbox. The TypeScript argv carried `--dangerously-skip-permissions`, codex's
//! `--dangerously-bypass-approvals-and-sandbox`, OpenCode `--auto` and the cursor and grok
//! equivalents; those are gone (RUST-7 deviation). The caller wrote the prompt file under
//! `link/sessions`; this reads it back, so a caller never supplies a command.
#![allow(clippy::result_large_err)]
use crate::opener::{OpenTarget, TerminalRequest, open_terminal};
use pacer_admission::{Blocker, BlockerKind, begin_blocker};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_status::cursor_cli::{is_cursor_family, resolve_build_cli};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

pub const PLANNERS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

/// `/^[A-Za-z0-9_-]{1,128}$/`.
fn valid_id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The Cursor CLI takes the brief inline; Grok Build is told to read the private prompt file.
fn cursor_family_argv(
    path: &str,
    kind: Option<&str>,
    prompt: &str,
    prompt_file: &str,
) -> Vec<String> {
    let task = if kind == Some("grok") {
        let quoted = serde_json::to_string(prompt_file).unwrap_or_default();
        format!("Read the complete task instructions in {quoted} and carry them out.")
    } else {
        prompt.to_owned()
    };
    vec![path.to_owned(), "--".into(), task]
}

/// The agent's own start-up argv with `prompt`: its normal prompt, never a permission-skipping
/// flag. `prompt_file` is what a cursor-family agent is told to read instead of an inline brief.
pub fn planner_argv(
    ctx: &Ctx,
    agent: &str,
    prompt: &str,
    prompt_file: &str,
) -> Result<Vec<String>, CoreError> {
    let words = |list: &[&str]| {
        list.iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>()
    };
    if is_cursor_family(agent) {
        let found = resolve_build_cli(ctx, None, &ctx.env, agent, true);
        if let Some(reason) = found.reason {
            return Err(invalid(reason));
        }
        let path = found
            .path
            .ok_or_else(|| invalid("the planner CLI was not found"))?
            .to_string_lossy()
            .into_owned();
        return Ok(cursor_family_argv(&path, found.kind, prompt, prompt_file));
    }
    let mut argv = match agent {
        "opencode" => words(&["opencode", "--standalone", "--prompt"]),
        "claude-code" => words(&["claude", "--"]),
        _ => words(&["codex", "--no-daemon", "--"]),
    };
    argv.push(prompt.to_owned());
    Ok(argv)
}

/// Opens the planner terminal for a prompt file `link/sessions/<id>.md` the caller already wrote.
/// `builtin` opens it in the app's terminal; otherwise in the configured terminal app or tmux.
pub async fn open_planner_terminal(ctx: &Ctx, request: &Value) -> Result<Value, CoreError> {
    let text = |name: &str| request.get(name).and_then(Value::as_str);
    let agent = text("agent")
        .filter(|a| PLANNERS.contains(a))
        .ok_or_else(|| invalid("invalid strategy terminal request"))?;
    let id = text("id")
        .filter(|id| valid_id(id))
        .ok_or_else(|| invalid("invalid strategy terminal request"))?;
    let request_id = match request.get("requestId") {
        None | Some(Value::Null) => None,
        Some(Value::String(rid)) if valid_id(rid) => Some(rid.clone()),
        Some(_) => return Err(invalid("invalid strategy terminal request")),
    };
    let worktree = match request.get("worktree") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) => Some(PathBuf::from(path)),
        Some(_) => return Err(invalid("invalid strategy terminal request")),
    };
    let file = ctx
        .pacer_home
        .join("link")
        .join("sessions")
        .join(format!("{id}.md"));
    let prompt = std::fs::read_to_string(&file)
        .map_err(|e| CoreError::new(Code::Internal, format!("strategy prompt unavailable: {e}")))?;
    let argv = planner_argv(ctx, agent, &prompt, &file.to_string_lossy())?;
    let lease = begin_blocker(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Operation,
            id: "strategy-build".into(),
            label: "Opening strategy planning session".into(),
        },
    )
    .map_err(|e| CoreError::new(Code::Conflict, e.to_string()))?;
    let held = lease
        .claim()
        .map_err(|e| CoreError::new(Code::Conflict, e.to_string()));
    let opened = match held {
        Ok(_) => {
            let target = if request.get("builtin") == Some(&Value::Bool(true)) {
                OpenTarget::Builtin
            } else {
                OpenTarget::Auto
            };
            open_terminal(
                ctx,
                TerminalRequest {
                    argv,
                    env: BTreeMap::new(),
                    title: "pacer strategy".into(),
                    target,
                    worktree,
                    request_id,
                },
            )
            .await
        }
        Err(error) => Err(error),
    };
    let _ = lease.finish();
    let opened = opened?;
    serde_json::to_value(opened).map_err(|e| CoreError::new(Code::Internal, e.to_string()))
}

#[cfg(test)]
mod tests;
