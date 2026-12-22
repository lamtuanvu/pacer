//! Ordinary planner guard (`src/guard/guard.ts`). Strict managed-attempt enforcement stays
//! in `dispatch/guard.rs` and takes precedence, including when stdin is malformed.
use super::{session, status, text};
use pacer_foundation::Ctx;
use pacer_routing::classify::{self, Adapters, Ask, Config, Decision};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashMap, io::Write, os::unix::fs::OpenOptionsExt};

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn pattern(pattern: &str, value: &str) -> bool {
    let pattern = pattern
        .split('*')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(".*");
    Regex::new(&format!("(?i)^{pattern}$")).is_ok_and(|r| r.is_match(value))
}
fn render(planner: &str, reason: Option<&str>) -> String {
    if planner == "cursor" {
        return reason
            .map_or_else(
                || json!({"permission":"allow"}),
                |r| json!({"permission":"deny","user_message":r}),
            )
            .to_string();
    }
    reason.map_or_else(String::new, |r| json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":r}}).to_string())
}
pub(super) fn label(ctx: &Ctx, id: &str, blocked: bool) {
    label_source(ctx, id, blocked, "rules");
}
fn label_source(ctx: &Ctx, id: &str, blocked: bool, source: &str) {
    let _ = std::fs::create_dir_all(&ctx.pacer_home);
    let path = ctx.pacer_home.join("labels.jsonl");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(path)
    {
        let _ = writeln!(
            file,
            "{}",
            json!({"ts":ctx.now,"type":"guard_verdict","event_id":id,"blocked":blocked,"source":source})
        );
    }
}

fn assignment<'a>(mut rest: &'a str, into: &mut HashMap<String, String>) -> &'a str {
    let Ok(re) =
        Regex::new(r#"^([A-Za-z_][A-Za-z0-9_]*)=("((?:[^"\\]|\\.)*)"|'([^']*)'|(\S*))\s*"#)
    else {
        return rest;
    };
    while let Some(m) = re.captures(rest) {
        if let (Some(key), Some(value), Some(all)) =
            (m.get(1), m.get(3).or(m.get(4)).or(m.get(5)), m.get(0))
        {
            into.insert(key.as_str().into(), value.as_str().into());
            rest = &rest[all.end()..];
        } else {
            break;
        }
    }
    rest
}
fn expand(ctx: &Ctx, value: &str) -> String {
    for prefix in ["~", "$HOME", "${HOME}"] {
        if let Some(rest) = value.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("{}{rest}", ctx.home.display());
        }
    }
    value.into()
}
fn shell_launch(ctx: &Ctx, command: &str, strategy: &Value, depth: usize) -> Option<String> {
    if depth > 32 {
        return None;
    }
    let re = Regex::new(r#"^\s*-c\s+("((?:[^"\\]|\\.)*)"|'([^']*)'|(\S+))"#).ok()?;
    let split = Regex::new(r"&&|\|\||;|\n").ok()?;
    for pipeline in command.split('|') {
        let mut exported = HashMap::new();
        for segment in split.split(pipeline) {
            let mut rest = segment.trim_start();
            if let Some(after) = rest.strip_prefix("export ") {
                let mut assignments = HashMap::new();
                if assignment(after.trim_start(), &mut assignments)
                    .trim()
                    .is_empty()
                {
                    exported.extend(assignments);
                    continue;
                }
            }
            loop {
                let next = ["env", "exec"].iter().find_map(|p| {
                    rest.strip_prefix(p)
                        .filter(|v| v.starts_with(char::is_whitespace))
                        .map(str::trim_start)
                        .filter(|v| !v.starts_with('-'))
                });
                match next {
                    Some(next) => rest = next,
                    None => break,
                }
            }
            let mut assignments = exported.clone();
            rest = assignment(rest, &mut assignments);
            let word = rest.split_whitespace().next().unwrap_or("");
            let program = word.rsplit('/').next().unwrap_or("");
            if matches!(program, "bash" | "sh" | "zsh") {
                if let Some(m) = re.captures(&rest[word.len()..])
                    && let Some(script) = m.get(2).or(m.get(3)).or(m.get(4))
                    && let Some(cli) = shell_launch(ctx, script.as_str(), strategy, depth + 1)
                {
                    return Some(cli);
                }
                continue;
            }
            if !matches!(program, "claude" | "codex" | "pi" | "opencode") {
                continue;
            }
            if assignments
                .get("PACER_ROLE")
                .is_some_and(|v| v.trim() == "executor")
            {
                return Some(program.into());
            }
            let var = match program {
                "claude" => "CLAUDE_CONFIG_DIR",
                "codex" => "CODEX_HOME",
                _ => continue,
            };
            if let Some(value) = assignments.get(var) {
                let target = status::resolve(expand(ctx, value));
                if strategy["accounts"]
                    .as_object()
                    .into_iter()
                    .flat_map(|a| a.values())
                    .any(|a| {
                        a["kind"] == program
                            && status::folder(ctx, a).is_some_and(|p| status::resolve(p) == target)
                    })
                {
                    return Some(program.into());
                }
            }
        }
    }
    None
}

fn slice_field(input: &str, pointer: &str, limit: usize) -> String {
    let raw = pacer_js_json::quoted::parse(input.as_bytes()).unwrap_or(Value::Null);
    let units =
        pacer_js_json::quoted::utf16(raw.pointer(pointer).and_then(Value::as_str).unwrap_or(""));
    super::quoted_units(&units[..units.len().min(limit)])
}

pub(super) fn run(ctx: &Ctx, planner: &str, input: &str) -> String {
    run_with_adapters(ctx, planner, input, &Adapters::new())
}

pub(super) fn run_with_adapters(
    ctx: &Ctx,
    planner: &str,
    input: &str,
    adapters: &Adapters,
) -> String {
    run_with(ctx, planner, input, adapters, || status::status(ctx, None))
}

pub(super) fn run_with(
    ctx: &Ctx,
    planner: &str,
    input: &str,
    adapters: &Adapters,
    get_status: impl FnOnce() -> Result<Value, String>,
) -> String {
    if !["claude-code", "codex", "cursor"].contains(&planner) {
        return String::new();
    }
    let allow = || render(planner, None);
    let Some(raw) = super::input(input) else {
        return allow();
    };
    if !raw.is_object() {
        return allow();
    }
    if !session::applies(ctx, planner, input)
        || ctx
            .env
            .get("PACER")
            .is_some_and(|v| v.eq_ignore_ascii_case("off"))
    {
        return allow();
    }
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).unwrap_or(json!({}));
    let shell = planner == "claude-code" && raw["tool_name"] == "Bash";
    let (kind, _prompt) = if planner == "cursor" {
        (
            raw["subagent_type"].as_str().unwrap_or("generalPurpose"),
            s(&raw["task"]),
        )
    } else {
        let tools = if planner == "codex" {
            ["spawn_agent", "Agent"]
        } else {
            ["Agent", "Task"]
        };
        if !shell && !tools.contains(&s(&raw["tool_name"])) {
            return allow();
        }
        let fields = &raw["tool_input"];
        if planner == "codex" {
            (
                fields["agent_type"].as_str().unwrap_or("default"),
                s(&fields["message"]),
            )
        } else {
            (
                fields["subagent_type"]
                    .as_str()
                    .unwrap_or("general-purpose"),
                s(&fields["prompt"]),
            )
        }
    };
    let launch = if shell {
        shell_launch(ctx, s(&raw["tool_input"]["command"]), &strategy, 0)
    } else {
        None
    };
    if shell && launch.is_none() {
        return allow();
    }
    let state = if shell {
        json!({"shell_cli":launch,"command":slice_field(input, "/tool_input/command", 4000)})
    } else {
        let mut st = json!({"subagent_type":super::quoted_units(&kind.encode_utf16().collect::<Vec<_>>()),"prompt":slice_field(input, if planner == "cursor" { "/task" } else if planner == "codex" { "/tool_input/message" } else { "/tool_input/prompt" }, 4000)});
        if planner == "cursor" && raw["subagent_model"].is_string() {
            st["model"] = json!(slice_field(input, "/subagent_model", usize::MAX));
        }
        st
    };
    // Hash JSON.stringify bytes, including a split UTF-16 surrogate at the cutoff.
    use sha2::{Digest, Sha256};
    let state_json = pacer_js_json::quoted::stringify(&state);
    let id: String = Sha256::digest(state_json.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    let verdict = |reason: Option<String>| {
        label(ctx, &id, reason.is_some());
        render(planner, reason.as_deref())
    };
    if !shell {
        // With `pacer-classify` off no classifier has an opinion and none is logged.
        let opinion = pacer_plugin_ops::bundled::is_on(ctx, "pacer-classify").then(|| {
            classify::decide(
                ctx,
                &Config::from_strategy(&strategy),
                adapters,
                &Ask {
                    decision: Decision::Guard,
                    state: &state,
                    acted_on: true,
                    task_id: None,
                    use_adapter: None,
                },
            )
        });
        if opinion
            .and_then(Result::ok)
            .is_some_and(|d| d.adapter != "rules" && !d.fallback && d.answer.value == false)
        {
            label_source(ctx, &id, false, "classifier");
            return allow();
        }
        if [
            "Explore",
            "Plan",
            "claude-code-guide",
            "statusline-setup",
            "*reviewer*",
            "*analyzer*",
            "pr-review-toolkit:*",
            "pacer-*",
            "pacer:*",
        ]
        .iter()
        .any(|p| pattern(p, kind))
        {
            return verdict(None);
        }
    }
    let Ok(st) = get_status() else {
        return allow();
    };
    let providers = st["providers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !shell
        && providers
            .iter()
            .any(|p| kind.eq_ignore_ascii_case(&format!("{}-executor", s(&p["id"]))))
    {
        return verdict(None);
    }
    let planner_status = providers.iter().find(|p| p["id"] == st["planner"]);
    let alternative = st["executors"]["ranked"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["eligibility"]["state"] == "eligible");
    if planner_status.is_none_or(|p| p["verdict"] == "UNKNOWN")
        || st["mode"] == "relaxed"
        || alternative.is_none()
    {
        return verdict(None);
    }
    let planner_name = text::name(s(&st["planner"]));
    let alternative = alternative.map_or("", |e| s(&e["id"]));
    let mode = s(&st["mode"]);
    let prefix = if let Some(cli) = launch {
        format!(
            "pacer: this shell command starts '{cli}' as a pacer-managed executor, so it would spend {planner_name}'s own quota outside pacer's routing, review and budget (mode: {mode})."
        )
    } else {
        format!(
            "pacer: '{kind}' is a {planner_name} subagent, so it spends {planner_name}'s own quota (mode: {mode})."
        )
    };
    verdict(Some(format!(
        "{prefix} Delegate execution work with `pacer delegate --brief-file - --json` (top executor now: {alternative}) and a self-contained brief: goal, absolute repo path, scope, acceptance command. If this needs planner-level judgement (design, review), do it in the main conversation, or ask the user to start the session with PACER=off. (pacer event {id}: if this block was wrong, ask the user to start the session with PACER=off; with the pacer MCP tools connected, call guard_feedback with event_id \"{id}\" and correct=false)"
    )))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn shell_launch_forms_and_globs_match_typescript() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            temp.path().into(),
            temp.path().join("pacer"),
            Default::default(),
            1.0,
        );
        for command in [
            "env PACER_ROLE=executor codex exec",
            "export PACER_ROLE=executor; codex exec",
            "bash -c 'PACER_ROLE=executor claude hi'",
        ] {
            assert!(
                shell_launch(&ctx, command, &json!({}), 0).is_some(),
                "{command}"
            );
        }
        assert!(shell_launch(&ctx, "echo codex", &json!({}), 0).is_none());
        assert!(pattern("*reviewer*", "SecurityReviewer"));
        assert!(!pattern("x.y", "xay"));
    }
}
