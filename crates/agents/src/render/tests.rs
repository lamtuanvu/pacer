#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Goldens of the log rendering per driver, over the recorded fixtures of each driver's tests.

use super::*;
use serde_json::json;

const CLAUDE: &str = include_str!("../../tests/fixtures/claude/edge-cases.json");
const CLAUDE_RECORDED: &str = include_str!("../../tests/fixtures/claude/claude-code.json");
const CODEX: &str = include_str!("../../tests/fixtures/codex/edge-cases.json");
const ACP: &str = include_str!("../../tests/fixtures/acp/opencode.json");

fn lines(msgs: &[Value]) -> Vec<JournalLine> {
    msgs.iter()
        .enumerate()
        .map(|(i, msg)| JournalLine {
            seq: i as u64 + 1,
            dir: Dir::Out,
            at: 0,
            msg: msg.clone(),
        })
        .collect()
}

fn fixture(text: &str, key: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(text).unwrap()[key]
        .as_array()
        .unwrap()
        .clone()
}

fn rendered(driver: &str, msgs: &[Value]) -> String {
    render(driver, &lines(msgs))
}

#[test]
fn claude_renders_text_tools_and_skips_deltas_and_prompts() {
    let out = rendered(claude::DRIVER_ID, &fixture(CLAUDE, "text_around_tool"));
    assert_eq!(
        out,
        "Let me check.\n[tool] mcp__pacer__snapshot\n[subagent] inner subagent text\n Two tasks need you.\n Start with the first.\n"
    );
    let mut with_prompt = lines(&[
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "hi"}]}}),
    ]);
    with_prompt.insert(
        0,
        JournalLine {
            seq: 0,
            dir: Dir::In,
            at: 0,
            msg: json!({"type": "user", "message": {"content": "the brief"}}),
        },
    );
    assert_eq!(render(claude::DRIVER_ID, &with_prompt), "hi\n");
}

#[test]
fn claude_recorded_turn_renders_the_answer_once() {
    let turn = serde_json::from_str::<Value>(CLAUDE_RECORDED).unwrap()["turn"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        rendered(claude::DRIVER_ID, &turn),
        "Hello there, nice meeting you!\n"
    );
}

#[test]
fn claude_renders_tool_results_and_failures() {
    let out = rendered(
        claude::DRIVER_ID,
        &[
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": "ls -l"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": [{"type": "text", "text": "total 0"}]}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "is_error": true, "content": "denied"}]}}),
            json!({"type": "result", "subtype": "error_max_turns", "is_error": true}),
            json!({"_raw": "not-json"}),
        ],
    );
    assert_eq!(
        out,
        "[tool] Bash ls -l\n[result] total 0\n[result error] denied\n[error] error_max_turns\nnot-json\n"
    );
}

#[test]
fn codex_renders_completed_items_and_errors_not_deltas() {
    assert_eq!(
        rendered(codex::DRIVER_ID, &fixture(CODEX, "leak_turn")),
        "[tool] shell\n"
    );
    assert_eq!(
        rendered(codex::DRIVER_ID, &fixture(CODEX, "deny_turn")),
        "[tool] pacer/snapshot\n"
    );
    assert_eq!(
        rendered(codex::DRIVER_ID, &fixture(CODEX, "thread_usage_turn")),
        "ok\n"
    );
    assert_eq!(
        rendered(codex::DRIVER_ID, &fixture(CODEX, "failed_usage_limit")),
        "half the work done\n[retry] stream disconnected\n[error] You've hit your usage limit. Try again in 2 hours.\n"
    );
    let command = rendered(
        codex::DRIVER_ID,
        &[
            json!({"method": "item/completed", "params": {"item": {"type": "commandExecution", "command": "echo x", "exitCode": 0, "aggregatedOutput": "x\n"}}}),
        ],
    );
    assert_eq!(command, "[tool] shell echo x\n[result] exit 0 x\n");
}

#[test]
fn acp_joins_chunks_and_renders_tools() {
    let out = rendered(acp::DRIVER_ID, &fixture(ACP, "turn_updates"));
    assert_eq!(
        out,
        "[tool] shell (execute)\n[result] completed ok\n[plan] write out.txt\nanswer to: do the task\n"
    );
    let ended = rendered(
        acp::DRIVER_ID,
        &[
            json!({"method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "done"}}}}),
            json!({"id": 3, "result": {"stopReason": "end_turn"}}),
            json!({"id": 4, "result": {"stopReason": "cancelled"}}),
        ],
    );
    assert_eq!(ended, "done\n[stop] cancelled\n");
}

#[test]
fn an_unknown_driver_gets_clipped_json() {
    let long = "x".repeat(600);
    let out = rendered("fake", &[json!({"type": "result", "text": long})]);
    assert!(out.starts_with("{\"type\":\"result\""), "{out}");
    assert!(out.ends_with("...\n") && out.len() < 450, "{out}");
}

#[test]
fn acp_pages_never_glue_a_text_line_to_the_next_line() {
    let chunk = json!({"method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "I will list files"}}}});
    let tool = json!({"method": "session/update", "params": {"update": {"sessionUpdate": "tool_call", "title": "ls", "kind": "execute"}}});
    let both = rendered(acp::DRIVER_ID, &[chunk.clone(), tool.clone()]);
    let split = rendered(acp::DRIVER_ID, &[chunk]) + &rendered(acp::DRIVER_ID, &[tool]);
    assert_eq!(both, "I will list files\n[tool] ls (execute)\n");
    assert_eq!(split, both);
}
