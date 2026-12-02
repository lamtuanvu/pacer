//! Unit tests for `crates/install/src/guard.rs`, transcribing the guard unit
//! cases from `test/guard.test.ts` (B10-5 plan 5.3).
//!
//! These exercise the pure helpers (`globMatch`, `parseGuardInput`,
//! `detectShellExecutorLaunch`, `renderGuard`) against their Rust signatures.
//! Managed-home cases create a fake strategy under a deterministically-named
//! temp dir (no machine-specific paths).

use super::*;
use pacer_foundation::Ctx;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

fn ctx() -> Ctx {
    Ctx {
        home: std::env::temp_dir(),
        pacer_home: std::env::temp_dir(),
        env: HashMap::new(),
        now: 0.0,
    }
}

/// A unique temp home so parallel managed-home tests never collide and the
/// files survive long enough for `canonicalize` to see real directories.
fn unique_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pacer-guard-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------------------
// globMatch (`test/guard.test.ts:34`)
// ---------------------------------------------------------------------------

#[test]
fn glob_matches_wildcards() {
    assert!(glob_match("*reviewer*", "pr-reviewer"));
    assert!(glob_match("pacer-*", "pacer-delegate"));
    assert!(glob_match("Explore", "Explore"));
    assert!(!glob_match("Plan", "Explore"));
    assert!(!glob_match("claude-code-guidex", "claude-code-guide"));
    // case-insensitive
    assert!(glob_match("explore", "Explore"));
    // `pacer-*` is anchored: `pacer` (no trailing `-`) must not match.
    assert!(!glob_match("pacer-*", "pacer"));
    assert!(glob_match("pacer:*", "Pacer:worker"));
    assert!(!glob_match("pacer:*", "xpacer:worker"));
}

#[test]
fn glob_matches_follow_the_allow_type_rules() {
    // From `test/guard.test.ts:51` — helpers and reviewer/analyzer globs,
    // pacer agents and provider executors all match case-insensitively.
    for t in [
        "EXPLORE",
        "plan",
        "CLAUDE-CODE-GUIDE",
        "StatusLine-Setup",
        "security-REVIEWER",
        "code-analyzer-extra",
        "PR-REVIEW-TOOLKIT:code",
        "PACER-worker",
        "Pacer:worker",
    ] {
        assert!(
            ALLOW_TYPES.iter().any(|p| glob_match(p, t)),
            "{t} should match the allow types"
        );
    }
    for t in ["unknown-executor", "Explore-implementer", "xpr-review-toolkit:code", "pacer"] {
        assert!(
            !ALLOW_TYPES.iter().any(|p| glob_match(p, t)),
            "{t} should not match the allow types"
        );
    }
}

// ---------------------------------------------------------------------------
// parseGuardInput (`test/guard.test.ts:39`)
// ---------------------------------------------------------------------------

#[test]
fn parse_guard_input_non_object() {
    assert!(parse_guard_input("claude-code", &json!([1, 2])).is_none());
    assert!(parse_guard_input("claude-code", &json!(null)).is_none());
    assert!(parse_guard_input("claude-code", &json!("text")).is_none());
    assert!(parse_guard_input("codex", &json!(42)).is_none());
    assert!(parse_guard_input("cursor", &json!(null)).is_none());
    // Unknown planner (not claude-code/codex/cursor) always fails.
    assert!(parse_guard_input("opencode", &json!({ "tool_name": "Agent" })).is_none());
}

#[test]
fn parse_guard_input_claude_code_agent_and_task() {
    let raw = json!({
        "tool_name": "Agent",
        "tool_input": { "subagent_type": "test-runner", "prompt": "run tests" }
    });
    let parsed = parse_guard_input("claude-code", &raw).expect("parsed");
    assert_eq!(parsed["subagentType"], "test-runner");
    assert_eq!(parsed["prompt"], "run tests");
    // Task is a valid claude-code tool (`test/guard.test.ts:110`).
    let task = parse_guard_input("claude-code", &json!({
        "tool_name": "Task",
        "tool_input": { "subagent_type": "Plan", "prompt": "Design" }
    }))
    .expect("task parsed");
    assert_eq!(task["subagentType"], "Plan");
    assert_eq!(task["prompt"], "Design");
    // Defaults when the type or prompt are missing.
    let defaults = parse_guard_input("claude-code", &json!({
        "tool_name": "Agent",
        "tool_input": {}
    }))
    .expect("defaults");
    assert_eq!(defaults["subagentType"], "general-purpose");
    assert_eq!(defaults["prompt"], "");
    // A non-subagent tool (e.g. Read) is rejected.
    assert!(parse_guard_input("claude-code", &json!({ "tool_name": "Read", "tool_input": {} })).is_none());
    // A non-object tool_input falls back to empty fields.
    let bad_input = parse_guard_input("claude-code", &json!({ "tool_name": "Agent", "tool_input": 42 }))
        .expect("non-object input bails to defaults");
    assert_eq!(bad_input["subagentType"], "general-purpose");
    assert_eq!(bad_input["prompt"], "");
}

#[test]
fn parse_guard_input_codex_uppercase_and_agent_type() {
    // codex uses uppercase Agent and `agent_type`/`message`, lowercase bails.
    let raw = json!({ "tool_name": "Agent", "tool_input": { "agent_type": "default", "message": "Implement it" } });
    let parsed = parse_guard_input("codex", &raw).expect("codex Agent parsed");
    assert_eq!(parsed["subagentType"], "default");
    assert_eq!(parsed["prompt"], "Implement it");
    // spawn_agent is also a codex tool (`test/guard.test.ts:101`).
    let spawn = parse_guard_input("codex", &json!({
        "tool_name": "spawn_agent",
        "tool_input": { "agent_type": "default", "message": "x" }
    }))
    .expect("spawn_agent parsed");
    assert_eq!(spawn["subagentType"], "default");
    assert_eq!(spawn["prompt"], "x");
    // Lowercase `subagent_type` is not read by codex — only agent_type.
    let lower = parse_guard_input("codex", &json!({ "tool_name": "Agent", "tool_input": { "subagent_type": "x" } }))
        .expect("codex with lowercase subagent_type still parses");
    assert_eq!(lower["subagentType"], "default");
    // Defaults.
    let defaults = parse_guard_input("codex", &json!({ "tool_name": "spawn_agent", "tool_input": {} }))
        .expect("codex defaults");
    assert_eq!(defaults["subagentType"], "default");
    assert_eq!(defaults["prompt"], "");
    // agent_type set but no default-bypass; prompt defaults to empty.
    let plan = parse_guard_input("codex", &json!({ "tool_name": "spawn_agent", "tool_input": { "agent_type": "Plan" } }))
        .expect("codex Plan");
    assert_eq!(plan["subagentType"], "Plan");
    assert_eq!(plan["prompt"], "");
    // Non-subagent tool rejected.
    assert!(parse_guard_input("codex", &json!({ "tool_name": "Bash", "tool_input": {} })).is_none());
}

#[test]
fn parse_guard_input_cursor_flat() {
    // cursor reads flat `subagent_type`/`task` plus optional `subagent_model`.
    let raw = json!({ "subagent_type": "generalPurpose", "task": "Implement it", "subagent_model": "auto" });
    let parsed = parse_guard_input("cursor", &raw).expect("cursor parsed");
    assert_eq!(parsed["subagentType"], "generalPurpose");
    assert_eq!(parsed["prompt"], "Implement it");
    assert_eq!(parsed["model"], "auto");
    // Empty object uses defaults.
    let empty = parse_guard_input("cursor", &json!({})).expect("cursor empty");
    assert_eq!(empty["subagentType"], "generalPurpose");
    assert_eq!(empty["prompt"], "");
    assert!(empty.get("model").is_none());
}

// ---------------------------------------------------------------------------
// renderGuard (`test/guard.test.ts:231`)
// ---------------------------------------------------------------------------

#[test]
fn render_guard_frames_per_planner() {
    let reason = "why not";
    // claude-code / codex deny -> PreToolUse hookSpecificOutput frame.
    for planner in ["claude-code", "codex"] {
        let deny = render_guard(planner, false, reason);
        let frame: serde_json::Value = serde_json::from_str(&deny).unwrap();
        assert_eq!(frame["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(frame["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(frame["hookSpecificOutput"]["permissionDecisionReason"], reason);
        // allow -> empty string.
        assert_eq!(render_guard(planner, true, ""), "");
    }
    // cursor either-a-way: permission allow, or permission deny + user_message.
    let allow = render_guard("cursor", true, "");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&allow).unwrap(),
        json!({ "permission": "allow" })
    );
    let deny = serde_json::from_str::<serde_json::Value>(&render_guard("cursor", false, reason)).unwrap();
    assert_eq!(deny["permission"], "deny");
    assert_eq!(deny["user_message"], reason);
}

// ---------------------------------------------------------------------------
// detectShellExecutorLaunch (`test/guard.test.ts:221`)
// ---------------------------------------------------------------------------

#[test]
fn detect_shell_matches_pacer_role_executor_on_known_clis() {
    let c = ctx();
    for cli in ["claude", "codex", "pi", "opencode"] {
        assert_eq!(
            detect_shell_executor_launch(&c, &format!("PACER_ROLE=executor {cli} --model sonnet \"do work\"")),
            Some(cli.to_string())
        );
        assert_eq!(
            detect_shell_executor_launch(&c, &format!("cd /repo && PACER_ROLE=executor {cli} run")),
            Some(cli.to_string())
        );
        assert_eq!(
            detect_shell_executor_launch(&c, &format!("PACER_ROLE=executor /usr/local/bin/{cli} run")),
            Some(cli.to_string())
        );
        assert_eq!(detect_shell_executor_launch(&c, &format!("{cli} --help")), None);
    }
    assert_eq!(detect_shell_executor_launch(&c, "PACER_ROLE=executor npm test"), None);
    assert_eq!(detect_shell_executor_launch(&c, "PACER_ROLE=other claude --model sonnet"), None);
    assert_eq!(detect_shell_executor_launch(&c, "ls -la"), None);
}

fn with_managed_accounts() -> (Ctx, PathBuf) {
    let dir = unique_home("managed");
    let pacer_home = dir.join(".pacer");
    fs::create_dir_all(&pacer_home).unwrap();
    // Real account dirs so canonicalize resolves them.
    fs::create_dir_all(dir.join(".claude-claude1")).unwrap();
    fs::create_dir_all(dir.join(".codex-codex1")).unwrap();
    fs::write(
        pacer_home.join("strategy.yaml"),
        [
            "accounts:",
            "  personal-claude: {kind: claude}",
            "  claude1: {kind: claude, home: ~/.claude-claude1}",
            "  personal-codex: {kind: codex}",
            "  codex1: {kind: codex, home: ~/.codex-codex1}",
            "planner: claude-code#claude1",
            "routing:",
            "  - default: [claude-code, codex]",
            "",
        ]
        .join("\n"),
    )
    .unwrap();
    let c = Ctx {
        home: dir.clone(),
        pacer_home: pacer_home.clone(),
        env: HashMap::new(),
        now: 0.0,
    };
    let home_raw = dir.to_string_lossy().into_owned();
    let managed_claude = format!("{home_raw}/.claude-claude1");
    let managed_codex = format!("{home_raw}/.codex-codex1");
    let _ = (managed_claude, managed_codex);
    (c, dir)
}

#[test]
fn detect_shell_matches_a_pacer_managed_config_dir_but_not_the_default_folder() {
    let (c, dir) = with_managed_accounts();
    let home_raw = dir.to_string_lossy().into_owned();
    let claude_managed = format!("{home_raw}/.claude-claude1");
    let codex_managed = format!("{home_raw}/.codex-codex1");
    assert_eq!(
        detect_shell_executor_launch(
            &c,
            &format!("CLAUDE_CONFIG_DIR={claude_managed} claude --model sonnet --permission-mode bypassPermissions \"brief\"")
        ),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "CLAUDE_CONFIG_DIR=$HOME/.claude-claude1 claude --model sonnet"),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, &format!("CODEX_HOME={codex_managed} codex exec \"do work\"")),
        Some("codex".to_string())
    );
    // The default folder `~/.claude` is not a managed (non-default) account.
    assert_eq!(
        detect_shell_executor_launch(&c, &format!("CLAUDE_CONFIG_DIR={home_raw}/.claude claude --model sonnet")),
        None
    );
    // No config dir at all -> nothing managed.
    assert_eq!(detect_shell_executor_launch(&c, "claude --model sonnet"), None);
    // A managed claude dir but a different CLI (pi) does not use it.
    assert_eq!(
        detect_shell_executor_launch(&c, &format!("CLAUDE_CONFIG_DIR={claude_managed} pi run")),
        None
    );
    let _ = home_raw;
}

#[test]
fn detect_shell_matches_chaining_env_exec_export_and_bash_dash_c() {
    let c = ctx();
    assert_eq!(
        detect_shell_executor_launch(&c, "cd /repo; PACER_ROLE=executor claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "cd /repo\nPACER_ROLE=executor claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "echo hi | PACER_ROLE=executor claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "env PACER_ROLE=executor claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    // `exec codex ...` with no role or managed home is not a launch.
    assert_eq!(
        detect_shell_executor_launch(&c, "exec codex exec \"<brief>\" --dangerously-bypass"),
        None
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "exec env PACER_ROLE=executor codex exec \"<brief>\""),
        Some("codex".to_string())
    );
    // Export earlier in the same command persists.
    assert_eq!(
        detect_shell_executor_launch(&c, "export PACER_ROLE=executor; claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "export PACER_ROLE=executor && claude --model sonnet \"<brief>\""),
        Some("claude".to_string())
    );
    // bash -c / sh -c wrapping recurses.
    assert_eq!(
        detect_shell_executor_launch(&c, "bash -c 'PACER_ROLE=executor claude --model sonnet \"<brief>\"'"),
        Some("claude".to_string())
    );
    assert_eq!(
        detect_shell_executor_launch(&c, "sh -c \"PACER_ROLE=executor codex exec '<brief>'\""),
        Some("codex".to_string())
    );
    // An export not reached before `claude` (trailing export) must not match.
    assert_eq!(
        detect_shell_executor_launch(&c, "claude --model sonnet \"<brief>\"; export PACER_ROLE=executor"),
        None
    );
    // Export on the left of a pipe is a separate pipeline stage.
    assert_eq!(
        detect_shell_executor_launch(&c, "export PACER_ROLE=executor | claude --model sonnet \"<brief>\""),
        None
    );
    // A bare (non-exported) assignment statement does not persist to a later command.
    assert_eq!(
        detect_shell_executor_launch(&c, "PACER_ROLE=executor; claude --model sonnet \"<brief>\""),
        None
    );
    // env with other flags in front is a known, documented gap.
    assert_eq!(
        detect_shell_executor_launch(&c, "env -u HOME PACER_ROLE=executor claude --model sonnet"),
        None
    );
}