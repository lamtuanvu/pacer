//! Parity tests for the guard decision frame and the status text modes
//! (B10-5 plan 5.6), transcribing the non-strict planner path of
//! `test/cli-guard-parity.test.ts`, the messaging pure-logic cases of
//! `test/messaging-cli.test.ts`, and the status text cases of
//! `test/cli.test.ts`.
//!
//! These exercise the public native guard (`pacer_install::guard`) and the
//! pure status renderer (`pacer_cli_render::status`) with crafted,
//! deterministic `routing.status` values — no live service, no machine paths.

#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;

/// A normal planning-session status, mirroring `status()` in `test/guard.test.ts`:
/// planner verdict known, mode normal, a top eligible alternative (codex), so
/// `allowFromStatus` is false and the guard must deny.
fn guard_status() -> Value {
    json!({
        "generatedAt": 0,
        "strategy": "default",
        "planner": "claude-code",
        "mode": "normal",
        "disabled": false,
        "calendarPace": true,
        "providers": [
            { "id": "claude-code", "usage": "unmetered", "windows": [], "binding": null,
              "verdict": "OK", "installed": true, "stale": false },
            { "id": "codex", "usage": "unmetered", "windows": [], "binding": null,
              "verdict": "OK", "installed": true, "stale": false },
            { "id": "local", "usage": "unmetered", "windows": [], "binding": null,
              "verdict": "OK", "installed": true, "stale": false },
        ],
        "executors": {
            "ranked": [{ "id": "codex", "score": 1, "verdict": "OK", "reason": "ok",
                         "eligibility": { "state": "eligible" } }],
            "excluded": []
        }
    })
}

/// A unique temp pacer home so parallel tests never collide and no strategy
/// exists (fail-open planner policy, matching the TS `fakeCtx` with no repo).
fn guard_ctx() -> Ctx {
    let dir = std::env::temp_dir().join(format!(
        "pacer-guard-parity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let home = dir.clone();
    let pacer_home = dir.join(".pacer");
    fs::create_dir_all(&pacer_home).unwrap();
    Ctx {
        home,
        pacer_home,
        env: HashMap::new(),
        now: 0.0,
    }
}

fn run_guard(planner: &str, stdin: &str, status: Option<&Value>) -> String {
    pacer_install::guard::run_guard(&guard_ctx(), planner, stdin, status)
}

// ---------------------------------------------------------------------------
// Shell-guard decision frames (`test/guard.test.ts`)
// ---------------------------------------------------------------------------

#[test]
fn shell_guard_blocks_a_pacer_executor_launch_with_a_pre_tool_deny_frame() {
    // `PACER_ROLE=executor` marks a pacer-managed executor launch (`detectShellExecutorLaunch`).
    let command = "PACER_ROLE=executor codex exec x";
    let stdin = json!({ "tool_name": "Bash", "tool_input": { "command": command } }).to_string();
    let out = run_guard("claude-code", &stdin, Some(&guard_status()));
    let frame: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(frame["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(frame["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = frame["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    // The reason names the launched CLI, the mode, and the top executor, plus
    // the deterministic guard event tail (as the TS test asserts with `toContain`).
    assert!(reason.contains("this shell command starts 'codex'"), "{reason}");
    assert!(reason.contains("(mode: normal)"), "{reason}");
    assert!(reason.contains("top executor now: codex"), "{reason}");
    assert!(reason.contains("(pacer event "), "{reason}");
    assert!(reason.contains("correct=false)"), "{reason}");
}

#[test]
fn shell_guard_allows_an_ordinary_bash_command() {
    let stdin = json!({ "tool_name": "Bash", "tool_input": { "command": "ls -la" } }).to_string();
    // Not a recognized executor launch -> fail open, no output.
    assert_eq!(run_guard("claude-code", &stdin, Some(&guard_status())), "");
}

#[test]
fn shell_guard_exempts_strict_executor_mode() {
    // A strict executor session with a Bash tool falls through and is exempt.
    let dir = std::env::temp_dir().join(format!(
        "pacer-guard-strict-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join(".pacer")).unwrap();
    let ctx = Ctx {
        home: dir.clone(),
        pacer_home: dir.join(".pacer"),
        env: HashMap::from([
            ("PACER_ROLE".to_string(), "executor".to_string()),
            ("PACER_ENFORCEMENT_MODE".to_string(), "strict".to_string()),
        ]),
        now: 0.0,
    };
    let stdin = json!({ "tool_name": "Bash", "tool_input": { "command": "PACER_ROLE=executor codex exec x" } })
        .to_string();
    // A Bash tool_cmd under strict executor mode is allowed (`guard.test.ts:297`).
    assert_eq!(
        pacer_install::guard::run_guard(&ctx, "claude-code", &stdin, Some(&guard_status())),
        ""
    );
    // A non-Bash tool under strict executor mode is denied.
    let agent = json!({ "tool_name": "Agent", "tool_input": { "subagent_type": "Plan", "prompt": "x" } })
        .to_string();
    let denied: Value =
        serde_json::from_str(&pacer_install::guard::run_guard(&ctx, "claude-code", &agent, None)).unwrap();
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn guard_fails_open_on_bad_json_missing_status_and_unknown_planner() {
    // `bad json` -> fail open (empty), and cursor uses the permission frame.
    assert_eq!(run_guard("claude-code", "bad json", None), "");
    assert_eq!(run_guard("codex", "not json at all", None), "");
    // Unknown planner never emits a frame.
    assert_eq!(run_guard("opencode", "{\"tool_name\":\"Bash\"}", None), "");
    // Missing status fails open even for a would-be executor launch.
    let stdin = json!({ "tool_name": "Bash", "tool_input": { "command": "PACER_ROLE=executor codex exec x" } })
        .to_string();
    assert_eq!(run_guard("claude-code", &stdin, None), "");
}

#[test]
fn guard_emits_cursor_permission_frames() {
    // Cursor encodes allow/deny as a permission object (`renderGuard`).
    let subagent = json!({ "subagent_type": "Explore", "task": "look", "subagent_model": "auto" }).to_string();
    // Explore is an ALLOW_TYPES member -> allowed (permission: allow).
    let allow: Value = serde_json::from_str(&run_guard("cursor", &subagent, Some(&guard_status()))).unwrap();
    assert_eq!(allow, json!({ "permission": "allow" }));
    // A non-allow subagent under normal mode is denied with a user_message.
    let denied_in = json!({ "subagent_type": "custom-implementer", "task": "go" }).to_string();
    let denied: Value = serde_json::from_str(&run_guard("cursor", &denied_in, Some(&guard_status()))).unwrap();
    assert_eq!(denied["permission"], "deny");
    assert!(denied["user_message"].as_str().is_some());
    assert!(denied["user_message"]
        .as_str()
        .unwrap()
        .contains("custom-implementer"));
}

// ---------------------------------------------------------------------------
// Status text modes (`test/cli.test.ts`)
// ---------------------------------------------------------------------------

fn status_text() -> Value {
    json!({
        "mode": "normal",
        "planner": "codex",
        "generatedAt": 1.0,
        "providers": [{ "id": "codex", "verdict": "OK", "agent": "codex" }],
        "executors": { "ranked": [], "excluded": [] },
        "calendarPace": true
    })
}

#[test]
fn status_text_renders_mode_normal_and_policy_words() {
    use pacer_cli_render::status::render_text;
    let text = render_text(&status_text(), None);
    // "Mode: NORMAL - Codex is on pace. ..." plus policy and executor lines.
    assert!(text.contains("Mode: NORMAL - Codex is on pace."), "{text}");
    assert!(text.contains("policy: unknown"), "{text}");
    assert!(text.contains("No executor available. Codex does the work; keep it lean."), "{text}");
    // The planner's own verdict is declared: no "usage not measured yet".
    assert!(!text.contains("usage not measured yet"), "{text}");
}

#[test]
fn status_text_modes_follow_mode_guidance() {
    use pacer_cli_render::status::{mode_guidance, OFF};
    assert!(mode_guidance("normal", "Codex").contains("is on pace."));
    assert!(mode_guidance("strict", "Codex").contains("is AHEAD of its weekly pace"));
    assert!(mode_guidance("relaxed", "Codex").contains("is BEHIND pace"));
    assert!(mode_guidance("emergency", "Codex").contains("quota is EXHAUSTED"));
    assert!(OFF.contains("delegation policy is OFF for this session"));
}

#[test]
fn status_hook_frame_matches_session_start_shape() {
    use pacer_cli_render::status::render_hook;
    // claude-code wraps `Mode:` body into a SessionStart hook frame.
    let st = status_text();
    let frame: Value = serde_json::from_str(&render_hook(&st, "claude-code")).unwrap();
    assert_eq!(frame["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let context = frame["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(context.contains("Subscription budget status (pacer):"), "{context}");
    assert!(context.contains("Mode: NORMAL"), "{context}");
    // A non-hook planner returns the plain body text.
    assert!(render_hook(&st, "codex").contains("Mode: NORMAL"));
}

// ---------------------------------------------------------------------------
// Messaging pure-logic (`test/messaging-cli.test.ts`)
// ---------------------------------------------------------------------------

#[test]
fn msg_target_normalizes_task_ids_to_task_forms() {
    use pacer_cli::commands::msg::target;
    // A valid task id becomes task:<id>; other participant names pass through.
    assert_eq!(target("t-20261130-193258-babc"), "task:t-20261130-193258-babc");
    assert_eq!(target("human"), "human");
    assert_eq!(target("external:claude-code"), "external:claude-code");
    assert_eq!(target("external:codex:th"), "external:codex:th");
    // Not a task id (wrong lengths / characters) stays as-is.
    assert_eq!(target("t-20261130-193258-bab"), "t-20261130-193258-bab");
}

#[test]
fn msg_show_formats_messages_and_empty_state() {
    use pacer_cli::commands::msg::show;
    assert_eq!(show(&json!([])), "(no messages)");
    assert_eq!(show(&json!(null)), "(no messages)");
    let messages = json!([
        { "id": "m-1", "from": "human", "to": "external:codex", "kind": "message", "body": "status?" }
    ]);
    let out = show(&messages);
    assert!(out.contains("m-1  message  human -> external:codex"), "{out}");
    assert!(out.contains("status?"), "{out}");
    // Rows missing required fields are skipped, leaving the empty marker.
    assert_eq!(
        show(&json!([{ "id": "m-2", "from": "human" }])),
        "(no messages)"
    );
}