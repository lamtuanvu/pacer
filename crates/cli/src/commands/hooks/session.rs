use super::{status, text};
use crate::{caller_policy, env::CliEnv};
use pacer_foundation::Ctx;

pub(super) const OFF: &str =
    "pacer delegation policy is OFF for this session (PACER=off). Do the work directly.";

pub(super) fn applies(ctx: &Ctx, planner: &str, input: &str) -> bool {
    let env = CliEnv::from_vars(ctx.env.clone());
    if caller_policy::executor_session(&env, &std::env::current_dir().unwrap_or_default()) {
        return false;
    }
    if let Some(input) = super::input(input)
        && let Some(cwd) = input["cwd"].as_str()
        && caller_policy::executor_session(&env, std::path::Path::new(cwd))
    {
        return false;
    }
    pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .map_or(true, |s| s["planner"]["agent"] == planner)
}

fn policy(planner: &str) -> String {
    let name = match planner {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        _ => planner,
    };
    let budget = if matches!(planner, "claude-code" | "codex") {
        "The budget block arrives at session start. Read it before choosing work or an executor."
    } else {
        "At the start of every session, run `pacer status --json` and read its budget, mode and executor recommendations."
    };
    let subagents = if planner == "claude-code" {
        "Claude-model subagents (general-purpose, Sonnet, Haiku, …)".into()
    } else {
        format!("{name} subagents")
    };
    include_str!("policy.txt")
        .replace("${name}", name)
        .replace("${budget}", budget)
        .replace("${subagents}", &subagents)
        .replace(
            "${enforcement}",
            if planner == "opencode" {
                "Do not use them for execution work unless"
            } else {
                "A hook blocks them for execution work unless"
            },
        )
}

pub(super) fn start(ctx: &Ctx, planner: &str, input: &str) -> String {
    if !applies(ctx, planner, input) {
        return String::new();
    }
    let body = if ctx
        .env
        .get("PACER")
        .is_some_and(|p| p.eq_ignore_ascii_case("off"))
    {
        OFF.into()
    } else {
        let mut body = policy(planner);
        if let Ok(status) = status::status(ctx, None) {
            body.push_str("\n\n");
            body.push_str(&text::hook(&status, planner));
        }
        body
    };
    if planner == "cursor" {
        serde_json::json!({"additional_context":body}).to_string()
    } else {
        body
    }
}

pub(super) fn status_hook(ctx: &Ctx, planner: &str, input: &str) -> String {
    if !applies(ctx, planner, input) {
        return String::new();
    }
    status::status(ctx, Some(planner)).map_or_else(|_| "{}".into(), |st| text::hook(&st, planner))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::Value;
    #[test]
    fn policy_matches_typescript_for_every_planner() {
        let fixture: Value = serde_json::from_str(include_str!("render-fixtures.json")).unwrap();
        for (planner, expected) in fixture["policies"].as_object().unwrap() {
            assert_eq!(policy(planner), expected.as_str().unwrap());
        }
    }
}
