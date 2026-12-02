//! The planner guard hook, ported from `src/guard/guard.ts` and
//! `src/classify/state.ts`’s `stateHash` / `guardEventId`.
//!
//! `run_guard` decides whether an agent's tool call is allowed and returns the
//! frame the installed hook should print: deny JSON for Claude Code / Cursor,
//! empty string to allow. It is fail-open: any malformed input, missing
//! strategy, or failed status fetch allows the tool.

use crate::role::{account_folder, is_executor_session, planner_policy_applies};
use pacer_config::strategy::load_strategy;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const GUARD_PLANNERS: [&str; 3] = ["claude-code", "codex", "cursor"];

const ALLOW_TYPES: [&str; 9] = [
    "Explore",
    "Plan",
    "claude-code-guide",
    "statusline-setup",
    "*reviewer*",
    "*analyzer*",
    "pr-review-toolkit:*",
    "pacer-*",
    "pacer:*",
];

/// CLIs the shell guard recognizes as pacer-managed executors (issue #451).
const EXECUTOR_CLIS: [&str; 4] = ["claude", "codex", "pi", "opencode"];

fn dir_variable(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" => Some("CLAUDE_CONFIG_DIR"),
        "codex" => Some("CODEX_HOME"),
        _ => None,
    }
}

/// `stateHash` (`src/classify/state.ts`): sha256 hex of the given text.
fn state_hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// `guardEventId` — hash of the subagent type and the first 256 chars of prompt.
fn guard_event_id(input: &Value) -> String {
    let t = input.get("subagentType").and_then(Value::as_str).unwrap_or("");
    let cut: String = input
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    state_hash(&format!("{t}\u{0}{cut}"))
}

/// Only `*` is a wildcard; all other characters in agent names are literal
/// (`globMatch`).
pub fn glob_match(pattern: &str, value: &str) -> bool {
    let pattern = pattern.to_lowercase();
    let value = value.to_lowercase();
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    match_star(&p, &v, 0, 0)
}

fn match_star(pattern: &[char], value: &[char], mut pi: usize, mut vi: usize) -> bool {
    let mut star: Option<(usize, usize)> = None;
    while vi < value.len() {
        if pi < pattern.len() && (pattern[pi] == '*' || pattern[pi] == value[vi]) {
            if pattern[pi] == '*' {
                star = Some((pi, vi));
                pi += 1;
            } else {
                pi += 1;
                vi += 1;
            }
        } else if let Some((sp, _)) = star {
            pi = sp + 1;
            vi += 1;
            star = Some((sp, vi));
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

fn is_obj(v: &Value) -> bool {
    v.is_object()
}

/// `parseGuardInput`.
pub fn parse_guard_input(planner: &str, raw: &Value) -> Option<Value> {
    if !is_obj(raw) {
        return None;
    }
    if planner == "cursor" {
        let t = raw.get("subagent_type").and_then(Value::as_str).unwrap_or("generalPurpose");
        let p = raw.get("task").and_then(Value::as_str).unwrap_or("");
        let mut m = std::collections::BTreeMap::new();
        m.insert("subagentType".into(), json!(t));
        m.insert("prompt".into(), json!(p));
        if let Some(model) = raw.get("subagent_model").and_then(Value::as_str) {
            m.insert("model".into(), json!(model));
        }
        return Some(Value::Object(m.into_iter().collect()));
    }
    let tools: &[&str] = if planner == "claude-code" {
        &["Agent", "Task"]
    } else if planner == "codex" {
        &["spawn_agent", "Agent"]
    } else {
        return None;
    };
    let tool = raw.get("tool_name").and_then(Value::as_str)?;
    if !tools.contains(&tool) {
        return None;
    }
    let fields = raw.get("tool_input").filter(|f| f.is_object()).cloned().unwrap_or_else(|| json!({}));
    let (type_key, prompt_key) = if planner == "codex" {
        ("agent_type", "message")
    } else {
        ("subagent_type", "prompt")
    };
    let typ = fields.get(type_key).and_then(Value::as_str);
    let prompt = fields.get(prompt_key).and_then(Value::as_str);
    let subagent_type = typ.unwrap_or(if planner == "codex" { "default" } else { "general-purpose" });
    Some(json!({
        "subagentType": subagent_type,
        "prompt": prompt.unwrap_or(""),
    }))
}

fn expand_home(value: &str, home: &Path) -> String {
    if value == "~" || value == "$HOME" || value == "${HOME}" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if let Some(rest) = value.strip_prefix("$HOME/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if let Some(rest) = value.strip_prefix("${HOME}/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_string()
}

/// Resolved folders of this account kind's non-default accounts; only pacer is
/// meant to use them (docs/accounts.md).
fn managed_homes(ctx: &Ctx, kind: &str) -> Vec<PathBuf> {
    let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
        return Vec::new();
    };
    let mut homes = Vec::new();
    if let Some(accounts) = strategy.get("accounts").and_then(Value::as_object) {
        for account in accounts.values() {
            if account.get("kind").and_then(Value::as_str) != Some(kind) {
                continue;
            }
            if let Some(folder) = account_folder(ctx, account) {
                homes.push(
                    PathBuf::from(&folder)
                        .canonicalize()
                        .unwrap_or_else(|_| PathBuf::from(folder)),
                );
            }
        }
    }
    homes
}

fn cli_base_name(word: &str) -> &str {
    word.rsplit_once('/').map(|(_, b)| b).unwrap_or(word)
}

/// Leading `VAR=value` assignments before a program name, skipping a bare
/// `env`/`exec` prefix (with no flags). Best effort, not a shell parser.
fn parse_leading_assignments(segment: &str) -> (Vec<(String, String)>, Option<String>, String) {
    let mut rest = segment.trim_start().to_string();
    for _ in 0..2 {
        if let Some(r) = rest.strip_prefix("env ") {
            if !r.starts_with('-') {
                rest = r.trim_start().to_string();
                continue;
            }
        }
        if let Some(r) = rest.strip_prefix("exec ") {
            if !r.starts_with('-') {
                rest = r.trim_start().to_string();
                continue;
            }
        }
        break;
    }
    let mut assignments = Vec::new();
    loop {
        if let Some((k, v, consumed)) = parse_assignment(&rest) {
            assignments.push((k, v));
            rest = rest[consumed..].to_string();
        } else {
            break;
        }
    }
    let word = rest
        .trim_start()
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("")
        .to_string();
    let program = if word.is_empty() {
        None
    } else {
        Some(cli_base_name(&word).to_string())
    };
    let trimmed = rest.trim_start();
    let args_text = if word.len() >= trimmed.len() {
        String::new()
    } else {
        trimmed[word.len()..].to_string()
    };
    (assignments, program, args_text)
}

/// `VAR=value` assignment; returns (key, value, bytes consumed).
fn parse_assignment(segment: &str) -> Option<(String, String, usize)> {
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        i += 1;
    }
    if i == 0 || bytes.get(i) != Some(&b'=') {
        return None;
    }
    let key = &segment[..i];
    let val_start = i + 1;
    let val_rest = &segment[val_start..];
    if val_rest.starts_with('"') {
        let mut end = 1;
        let mut value = String::new();
        let b = val_rest.as_bytes();
        while end < b.len() {
            let ch = b[end] as char;
            if ch == '\\' && end + 1 < b.len() {
                value.push(b[end + 1] as char);
                end += 2;
            } else if ch == '"' {
                end += 1;
                break;
            } else {
                value.push(ch);
                end += 1;
            }
        }
        return Some((key.to_string(), value, val_start + end));
    }
    if val_rest.starts_with('\'') {
        let rel = &val_rest[1..];
        let end = rel.find('\'').map(|e| e + 2).unwrap_or(1);
        let value = val_rest[1..end.saturating_sub(1)].to_string();
        return Some((key.to_string(), value, val_start + end));
    }
    let val = val_rest
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("");
    Some((key.to_string(), val.to_string(), val_start + val.len()))
}

/// A pure `export VAR=value ...` segment with nothing else following.
fn parse_export_only(segment: &str) -> Option<Vec<(String, String)>> {
    let trimmed = segment.trim_start();
    if !trimmed.starts_with("export ") {
        return None;
    }
    let mut rest = trimmed["export ".len()..].to_string();
    let mut assignments = Vec::new();
    loop {
        if let Some((k, v, consumed)) = parse_assignment(&rest) {
            assignments.push((k, v));
            rest = rest[consumed..].to_string();
        } else {
            break;
        }
    }
    if rest.trim().is_empty() {
        Some(assignments)
    } else {
        None
    }
}

/// The quoted script argument of a leading `-c`.
fn dash_c_script(args_text: &str) -> Option<String> {
    let t = args_text.trim_start();
    if !t.starts_with("-c") {
        return None;
    }
    let rest = t.strip_prefix("-c").unwrap_or(t).trim_start();
    if rest.is_empty() {
        return None;
    }
    if rest.starts_with('"') {
        let end = rest[1..].find('"').map(|e| e + 2);
        return end.map(|e| rest[1..e.saturating_sub(1)].to_string());
    }
    if rest.starts_with('\'') {
        let end = rest[1..].find('\'').map(|e| e + 2);
        return end.map(|e| rest[1..e.saturating_sub(1)].to_string());
    }
    rest.split(|c: char| c.is_whitespace())
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Splits a pipeline stage into its shell-separated segments (`&&`, `||`,
/// `;`, newline), mirroring `parseExportOnly`'s doc and the TS
/// `pipeline.split(/&&|\|\||;|\n/)`. Empty segments are dropped.
fn split_segments(stage: &str) -> Vec<&str> {
    let bytes = stage.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let sep_len = match bytes[i] {
            b'&' if bytes.get(i + 1) == Some(&b'&') => 2,
            b'|' if bytes.get(i + 1) == Some(&b'|') => 2,
            b';' | b'\n' => 1,
            _ => 0,
        };
        if sep_len > 0 {
            if !stage[start..i].trim().is_empty() {
                out.push(&stage[start..i]);
            }
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    if !stage[start..].trim().is_empty() {
        out.push(&stage[start..]);
    }
    out
}

/// `detectShellExecutorLaunch`.
pub fn detect_shell_executor_launch(ctx: &Ctx, command: &str) -> Option<String> {
    for pipeline in command.split('|') {
        let mut exported: Vec<(String, String)> = Vec::new();
        for seg in split_segments(pipeline) {
            let seg = seg.trim_start();
            if let Some(assigns) = parse_export_only(seg) {
                exported.extend(assigns);
                continue;
            }
            let (assignments, program, args_text) = parse_leading_assignments(seg);
            let Some(program) = program else { continue };
            if program == "bash" || program == "sh" || program == "zsh" {
                if let Some(script) = dash_c_script(&args_text) {
                    if let Some(cli) = detect_shell_executor_launch(ctx, &script) {
                        return Some(cli);
                    }
                }
                continue;
            }
            if !EXECUTOR_CLIS.contains(&program.as_str()) {
                continue;
            }
            let mut merged: Vec<(String, String)> = exported.clone();
            merged.extend(assignments);
            let role = merged
                .iter()
                .find(|(k, _)| k == "PACER_ROLE")
                .map(|(_, v)| v)
                .cloned()
                .unwrap_or_default();
            if role.trim() == "executor" {
                return Some(program);
            }
            let Some(dir_var) = dir_variable(&program) else { continue };
            let Some(dir_val) = merged.iter().find(|(k, _)| k == dir_var).map(|(_, v)| v.to_string()) else {
                continue;
            };
            let expanded = expand_home(&dir_val, &ctx.home);
            let target = PathBuf::from(&expanded)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(expanded));
            if managed_homes(ctx, &program).contains(&target) {
                return Some(program);
            }
        }
    }
    None
}

fn display_name(agent: &str) -> String {
    match agent {
        "claude-code" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "cursor" => "Cursor".to_string(),
        _ => agent.to_string(),
    }
}

fn planner_display(st: &Value) -> String {
    display_name(st.get("planner").and_then(Value::as_str).unwrap_or(""))
}

fn planner_verdict_unknown(st: &Value) -> bool {
    let verdict = st
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|ps| {
            let planner = st.get("planner").and_then(Value::as_str);
            ps.iter()
                .find(|p| p.get("id").and_then(Value::as_str) == planner)
        })
        .and_then(|p| p.get("verdict").and_then(Value::as_str));
    verdict.is_none() || verdict == Some("UNKNOWN")
}

fn mode_of(st: &Value) -> String {
    st.get("mode").and_then(Value::as_str).unwrap_or("normal").to_string()
}

fn top_alternative(st: &Value) -> Option<String> {
    st.get("executors")
        .and_then(|e| e.get("ranked"))
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter().find(|e| {
                e.get("eligibility")
                    .and_then(|el| el.get("state"))
                    .and_then(Value::as_str)
                    == Some("eligible")
            })
        })
        .and_then(|e| e.get("id").and_then(Value::as_str))
        .map(String::from)
}

/// The guard verdict from a status: relaxed mode or no verified planner /
/// eligible alternative allows the tool; otherwise it is blocked.
fn allow_from_status(st: &Value) -> bool {
    mode_of(st) == "relaxed" || planner_verdict_unknown(st) || top_alternative(st).is_none()
}

/// `renderGuard`: deny frame text.
pub fn render_guard(planner: &str, allow: bool, reason: &str) -> String {
    if planner == "cursor" {
        return if allow {
            json!({ "permission": "allow" }).to_string()
        } else {
            json!({ "permission": "deny", "user_message": reason }).to_string()
        };
    }
    if allow {
        return String::new();
    }
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
    .to_string()
}

fn peek_tool_name(stdin: &str) -> Option<String> {
    serde_json::from_str::<Value>(stdin)
        .ok()
        .filter(|v| v.is_object())
        .and_then(|raw| raw.get("tool_name").and_then(Value::as_str).map(String::from))
}

/// The subagent guard (decides on an `Agent`/`Task` input).
fn decide_guard(ctx: &Ctx, input: &Value, st: Option<&Value>) -> Decision {
    if is_executor_session(ctx, &Value::Null)
        || ctx.env.get("PACER").map(|v| v.eq_ignore_ascii_case("off")).unwrap_or(false)
    {
        return Decision::Allow;
    }
    let subagent_type = input.get("subagentType").and_then(Value::as_str).unwrap_or("");
    if ALLOW_TYPES.iter().any(|p| glob_match(p, subagent_type)) {
        return Decision::Allow;
    }
    let Some(st) = st else { return Decision::Allow };
    if let Some(providers) = st.get("providers").and_then(Value::as_array) {
        for p in providers {
            if let Some(pid) = p.get("id").and_then(Value::as_str) {
                if subagent_type.eq_ignore_ascii_case(&format!("{pid}-executor")) {
                    return Decision::Allow;
                }
            }
        }
    }
    if allow_from_status(st) {
        return Decision::Allow;
    }
    let mode = mode_of(st);
    let alternative = top_alternative(st).unwrap_or_default();
    let planner = planner_display(st);
    let id = guard_event_id(input);
    let mut reason = format!(
        "pacer: '{subagent_type}' is a {planner} subagent, so it spends {planner}'s own quota (mode: {mode}). Delegate execution work with `pacer delegate --brief-file - --json` (top executor now: {alternative}) and a self-contained brief: goal, absolute repo path, scope, acceptance command. If this needs planner-level judgement (design, review), do it in the main conversation, or ask the user to start the session with PACER=off."
    );
    reason.push_str(&format!(
        " (pacer event {id}: if this block was wrong, ask the user to start the session with PACER=off; with the pacer MCP tools connected, call guard_feedback with event_id \"{id}\" and correct=false)"
    ));
    Decision::Deny(reason)
}

/// The shell-tool guard (decides on a Bash command that starts a managed CLI).
fn decide_shell_guard(ctx: &Ctx, raw: &Value, st: Option<&Value>) -> Decision {
    if is_executor_session(ctx, &Value::Null) {
        return Decision::Allow;
    }
    let command = raw
        .get("tool_input")
        .and_then(|ti| ti.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(launch) = detect_shell_executor_launch(ctx, command) else {
        return Decision::Allow;
    };
    let cut: String = command.chars().take(4000).collect();
    let id = state_hash(&format!(
        "{{\"shell_cli\":\"{launch}\",\"command\":{}}}",
        serde_json::json!(cut)
    ));
    let Some(st) = st else { return Decision::Allow };
    if allow_from_status(st) {
        return Decision::Allow;
    }
    let mode = mode_of(st);
    let alternative = top_alternative(st).unwrap_or_default();
    let planner = planner_display(st);
    let mut reason = format!(
        "pacer: this shell command starts '{launch}' as a pacer-managed executor, so it would spend {planner}'s own quota outside pacer's routing, review and budget (mode: {mode}). Delegate execution work with `pacer delegate --brief-file - --json` (top executor now: {alternative}) and a self-contained brief: goal, absolute repo path, scope, acceptance command. If this needs planner-level judgement (design, review), do it in the main conversation, or ask the user to start the session with PACER=off."
    );
    reason.push_str(&format!(
        " (pacer event {id}: if this block was wrong, ask the user to start the session with PACER=off; with the pacer MCP tools connected, call guard_feedback with event_id \"{id}\" and correct=false)"
    ));
    Decision::Deny(reason)
}

enum Decision {
    Allow,
    Deny(String),
}

/// `runGuard`: the installed guard hook verb. `status` is the (already
/// fetched) `routing.status` result; `None` means the status fetch failed and
/// the guard fails open.
pub fn run_guard(
    ctx: &Ctx,
    planner: &str,
    stdin: &str,
    status: Option<&Value>,
) -> String {
    if !GUARD_PLANNERS.contains(&planner) {
        return String::new();
    }
    // Strict-executor native-child guard: a Bash call falls through to the
    // ordinary flow; anything else under strict mode is denied.
    if ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor")
        && ctx.env.get("PACER_ENFORCEMENT_MODE").is_some_and(|m| m == "strict")
        && peek_tool_name(stdin).as_deref() != Some("Bash")
    {
        let reason = "pacer: native subagents are blocked for this managed attempt. Request child work with `pacer dispatch child --goal ... --request-id ...`.";
        return render_guard(planner, false, reason);
    }
    if is_executor_session(ctx, &Value::Null)
        || ctx.env.get("PACER").map(|v| v.eq_ignore_ascii_case("off")).unwrap_or(false)
    {
        return render_guard(planner, true, "");
    }
    let raw = match serde_json::from_str::<Value>(stdin) {
        Ok(v) if is_obj(&v) => v,
        _ => return render_guard(planner, true, ""),
    };
    if !planner_policy_applies(ctx, planner, &raw) {
        return render_guard(planner, true, "");
    }
    let decision = if planner == "claude-code"
        && raw.get("tool_name").and_then(Value::as_str) == Some("Bash")
    {
        decide_shell_guard(ctx, &raw, status)
    } else {
        match parse_guard_input(planner, &raw) {
            Some(input) => decide_guard(ctx, &input, status),
            None => Decision::Allow,
        }
    };
    match decision {
        Decision::Allow => render_guard(planner, true, ""),
        Decision::Deny(reason) => render_guard(planner, false, &reason),
    }
}

#[cfg(test)]
mod tests;