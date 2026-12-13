//! The texts pacer installs into other agents. Each is byte for byte what the TypeScript
//! planners wrote (`plugins/pacer-planners/skill.ts`, `packages/plugin-sdk/src/install/policy-text.ts`).

pub const PACER_SKILL: &str = include_str!("../assets/pacer-skill.md");
const POLICY: &str = include_str!("../assets/policy.md");

fn display_name(planner: &str) -> &str {
    match planner {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        other => other,
    }
}

/// The delegation policy a planner reads, as the managed block of its instructions file.
pub fn policy_text(planner: &str) -> String {
    let name = display_name(planner);
    let budget = if matches!(planner, "claude-code" | "codex") {
        "The budget block arrives at session start. Read it before choosing work or an executor."
    } else {
        "At the start of every session, run `pacer status --json` and read its budget, mode and executor recommendations."
    };
    let subagents = if planner == "claude-code" {
        "Claude-model subagents (general-purpose, Sonnet, Haiku, …)".to_string()
    } else {
        format!("{name} subagents")
    };
    let enforcement = if planner == "opencode" {
        "Do not use them for execution work unless"
    } else {
        "A hook blocks them for execution work unless"
    };
    POLICY
        .replace("{name}", name)
        .replace("{budget}", budget)
        .replace("{subagents}", &subagents)
        .replace("{enforcement}", enforcement)
}
