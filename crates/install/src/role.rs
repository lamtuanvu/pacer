//! Planner/executor role decisions, ported from `src/install/role.ts`.
//!
//! These helpers read the strategy document and the process environment to decide
//! whether the current process is a pacer executor or planner session. They never
//! register API ops; the caller owns the `routing.status` result.

use pacer_foundation::Ctx;
use pacer_config::strategy::load_strategy;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// ts `isTaskId` from `src/tasks/store.ts`: `^t-\d{8}-\d{6}-[0-9a-f]{4}$`.
pub fn is_task_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 22
        && b.starts_with(b"t-")
        && b[10] == b'-'
        && b[17] == b'-'
        && b[2..10].iter().all(u8::is_ascii_digit)
        && b[11..17].iter().all(u8::is_ascii_digit)
        && b[18..22]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// Third role: the run's orchestrator turn (Phase 2). Not an executor.
pub fn is_orchestrator_session(ctx: &Ctx) -> bool {
    ctx.env.get("PACER_ROLE").is_some_and(|r| r == "orchestrator")
}

/// `src/config/agent-id.ts` `AGENTS` — accounts an (agent, kind) pair allows.
const ACCOUNT_KIND: [(&str, &str); 5] = [
    ("claude-code", "claude"),
    ("codex", "codex"),
    ("cursor", "cursor"),
    ("agy", "agy"),
    ("opencode", "endpoint"),
];

fn allowed_pair(agent: &str, kind: &str) -> bool {
    ACCOUNT_KIND
        .iter()
        .any(|(a, k)| *a == agent && *k == kind)
}

/// `src/config/runner-id.ts` `formatRunnerId`.
fn format_runner_id(agent: &str, account: &str, host: Option<&str>, defaults: &Value) -> String {
    let mut s = agent.to_string();
    if !account.is_empty() && account != default_for(defaults, agent) {
        s.push('#');
        s.push_str(account);
    }
    if let Some(h) = host {
        if h != "local" {
            s.push('@');
            s.push_str(h);
        }
    }
    s
}

fn default_for(defaults: &Value, agent: &str) -> String {
    defaults
        .get(agent)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn acc_kind(acc: &Value) -> String {
    acc.get("kind").and_then(Value::as_str).unwrap_or("").to_string()
}

fn acc_has(acc: &Value, key: &str) -> bool {
    acc.get(key).is_some()
}

/// `src/config/runner-id.ts` `runnerDefaults`: the unique default (no home, no
/// orca account) account per agent.
pub fn runner_defaults(accounts: &Value) -> Value {
    let mut map = Map::new();
    let mut candidates: Vec<(&str, &Value)> = Vec::new();
    if let Some(a) = accounts.as_object() {
        candidates = a
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .collect();
    }
    for (agent, _kind) in ACCOUNT_KIND {
        let matches: Vec<&&Value> = candidates
            .iter()
            .filter(|(_, acc)| {
                allowed_pair(agent, &acc_kind(acc)) && !acc_has(acc, "home") && !acc_has(acc, "orcaAccount")
            })
            .map(|(_, acc)| acc)
            .collect();
        if matches.len() == 1 {
            let name = matches[0].get("name").and_then(Value::as_str).unwrap_or("").to_string();
            map.insert(agent.to_string(), json!(name));
        }
    }
    Value::Object(map)
}

/// `src/exec/orca/names.ts` `orcaWorktreeName`.
pub fn orca_worktree_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '.' || ch == '-' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    // collapse runs of dashes and dot-runs, trim edge . and -
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    while out.contains("..") {
        out = out.replace("..", ".");
    }
    let mut s = out;
    while s.starts_with('.') || s.starts_with('-') {
        s.remove(0);
    }
    while s.ends_with('.') || s.ends_with('-') {
        s.pop();
    }
    s
}

/// Resolve config folders without inspecting any credentials
/// (`src/install/role.ts` `accountFolder`). `account` is a strategy account.
pub fn account_folder(ctx: &Ctx, account: &Value) -> Option<String> {
    let source = account.get("source").and_then(Value::as_str);
    let kind = account.get("kind").and_then(Value::as_str);
    if source == Some("orca") && matches!(kind, Some("claude") | Some("codex")) {
        let id = account.get("orcaAccount").and_then(Value::as_str).unwrap_or("");
        return orca_account_home(ctx, kind.unwrap_or(""), id);
    }
    account
        .get("home")
        .and_then(Value::as_str)
        .map(|home| expand_home(home, &ctx.home))
}

/// `src/orca/accounts.ts` `orcaAccountHome`.
fn orca_account_home(ctx: &Ctx, kind: &str, id: &str) -> Option<String> {
    if !safe_id(id) {
        return None;
    }
    let root = ctx
        .env
        .get("ORCA_USER_DATA_PATH")
        .cloned()
        .unwrap_or_else(|| default_orca_user_data_dir(ctx));
    let path = PathBuf::from(&root).join(if kind == "claude" {
        "claude-profiles"
    } else {
        "codex-accounts"
    }).join(id).join("home");
    path.is_dir().then(|| path.to_string_lossy().into_owned())
}

fn safe_id(id: &str) -> bool {
    id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

fn default_orca_user_data_dir(ctx: &Ctx) -> String {
    // `src/link/paths.ts` `orcaUserDataDir`: `$HOME/orca-data` by default.
    ctx.home.join("orca-data").to_string_lossy().into_owned()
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

/// `isExecutorSession` — the caller works inside a pacer task worktree or an Orca
/// `pacer-<taskId>-<runId>` worktree.
pub fn is_executor_session(ctx: &Ctx, input: &Value) -> bool {
    if is_orchestrator_session(ctx) {
        return false;
    }
    if ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor") {
        return true;
    }
    let mut paths = vec![std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))];
    if let Some(cwd) = input.get("cwd").and_then(Value::as_str) {
        if !cwd.is_empty() {
            paths.push(PathBuf::from(cwd));
        }
    }
    let own = ctx.pacer_home.join("worktrees");
    let own_abs = own
        .canonicalize()
        .unwrap_or_else(|_| own.clone())
        .to_string_lossy()
        .into_owned();
    let own = format!("{own_abs}/");
    for p in &paths {
        let p = p.canonicalize().unwrap_or_else(|_| p.clone());
        let ps = p.to_string_lossy();
        if ps.starts_with(&own) {
            let id = ps
                .get(own.len()..)
                .and_then(|rest| rest.split('/').nth(1))
                .unwrap_or("");
            if !id.is_empty() && is_task_id(id) {
                return true;
            }
        }
    }
    for p in &paths {
        let ps = p.canonicalize().unwrap_or_else(|_| p.clone()).to_string_lossy().into_owned();
        // `/orca/workspaces/<ws>/pacer-<taskId>-<runId>` (Orca wide / mac); the run id is the
        // provider id Orca stores it as.
        let Some((task, run)) = orca_run_of(&ps) else {
            continue;
        };
        if !is_task_id(&task) {
            continue;
        }
        let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
            continue;
        };
        let ok = strategy
            .get("providers")
            .and_then(Value::as_object)
            .map(|prov| {
                prov.keys().any(|id| orca_worktree_name(id) == run)
            })
            .unwrap_or(false);
        if ok {
            return true;
        }
    }
    false
}

/// Parse an Orca worktree path: `pacer-<taskId>-<runId>`.
fn orca_run_of(path: &str) -> Option<(String, String)> {
    // `/orca/workspaces/<ws>/pacer-t-....-....`
    let marker = "/orca/workspaces/";
    let idx = path.find(marker)?;
    let rest = &path[idx + marker.len()..];
    // skip workspace name up to next '/'
    let after_ws = rest.find('/')?;
    let rest = &rest[after_ws + 1..];
    if !rest.starts_with("pacer-") {
        return None;
    }
    let rest = &rest["pacer-".len()..];
    let slash = rest.find(['/', ':']).unwrap_or(rest.len());
    let name = &rest[..slash];
    // split taskId (18 chars: t-8-6-4 = 1+1+8+1+6+1+4 = 22? task id is `t-\d{8}-\d{6}-xxxx`)
    let task_len = 22;
    if name.len() < task_len + 1 {
        return None;
    }
    let (task, run) = name.split_at(task_len);
    Some((task.to_string(), run.to_string()))
}

/// `plannerPolicyApplies(fresh ctx)`: whether the planner's own delegation
/// policy fetches the session status for `planner`.
pub fn planner_policy_applies(ctx: &Ctx, planner: &str, input: &Value) -> bool {
    if is_executor_session(ctx, input) {
        return false;
    }
    match load_strategy(&ctx.pacer_home) {
        Ok(strategy) => {
            strategy
                .get("planner")
                .and_then(|p| p.get("agent"))
                .and_then(Value::as_str)
                .is_some_and(|a| a == planner)
        }
        Err(_) => true, // Preserve existing missing-strategy/fail-open behavior.
    }
}

/// `hookInput`: parse stdin as JSON, tolerating malformed input.
pub fn hook_input(stdin: &str) -> Option<Value> {
    serde_json::from_str(stdin).ok()
}

/// `plannerSessionStrategy`: choose the strategy's planner account that matches
/// the session's config folder, mirroring TS. Operates on a parsed strategy.
pub fn planner_session_strategy(
    ctx: &Ctx,
    strategy: &Value,
    agent: &str,
) -> (Value, Vec<String>) {
    let variable = match agent {
        "claude-code" => "CLAUDE_CONFIG_DIR",
        "codex" => "CODEX_HOME",
        _ => return (strategy.clone(), Vec::new()),
    };
    let folder = ctx.env.get(variable).cloned();
    let default_folder = resolve_default(ctx, if agent == "codex" { ".codex" } else { ".claude" });
    let accounts: Vec<&Value> = strategy
        .get("accounts")
        .and_then(Value::as_object)
        .map(|a| a.values().collect())
        .unwrap_or_default();
    let paired: Vec<&Value> = accounts
        .iter()
        .filter(|a| allowed_pair(agent, a.get("kind").and_then(Value::as_str).unwrap_or("")))
        .copied()
        .collect();
    let matched = if let Some(f) = &folder {
        if resolve(&f) != default_folder {
            paired
                .iter()
                .find(|a| {
                    a.get("source")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s != "default")
                        && account_folder(ctx, a).map(|h| resolve(&h)).is_some_and(|h| h == resolve(&f))
                })
        } else {
            paired
                .iter()
                .find(|a| a.get("source").and_then(Value::as_str) == Some("default"))
        }
    } else {
        paired
            .iter()
            .find(|a| a.get("source").and_then(Value::as_str) == Some("default"))
    };
    let warnings = if folder.is_some() && resolve(folder.as_deref().unwrap_or("")) != default_folder && matched.is_none() {
        vec![UNKNOWN_PLANNER_FOLDER.to_string()]
    } else {
        Vec::new()
    };
    let account = matched.or_else(|| {
        paired
            .iter()
            .find(|a| a.get("source").and_then(Value::as_str) == Some("default"))
    });
    let mut strategy = strategy.clone();
    let Some(account) = account else {
        strategy
            .as_object_mut()
            .unwrap()
            .insert("planner".into(), json!({ "agent": agent, "account": "" }));
        return (strategy, warnings);
    };
    let account_name = account.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let model = account.get("model").cloned();
    let defaults = runner_defaults(strategy.get("accounts").unwrap_or(&Value::Null));
    let name = format_runner_id(agent, &account_name, None, &defaults);
    let mut runner = Map::new();
    runner.insert("id".into(), json!(name));
    runner.insert("name".into(), json!(name));
    runner.insert("agent".into(), json!(agent));
    runner.insert("account".into(), json!(account_name));
    runner.insert("host".into(), json!(Value::Null));
    if let Some(m) = model {
        runner.insert("model".into(), m);
    }
    let runners = strategy
        .as_object_mut()
        .unwrap()
        .entry("runners")
        .or_insert_with(|| json!({}));
    let entry = runners
        .as_object_mut()
        .and_then(|r| r.get(&name).cloned())
        .unwrap_or_else(|| Value::Object(runner.clone()));
    let runners = runners.as_object_mut().unwrap();
    runners.insert(name.clone(), entry);
    if let Some(planner) = strategy.as_object_mut().unwrap().get_mut("planner") {
        if let Some(obj) = planner.as_object_mut() {
            obj.insert("agent".into(), json!(agent));
            obj.insert("account".into(), json!(account_name));
        }
    }
    (strategy, warnings)
}

fn resolve_default(ctx: &Ctx, rel: &str) -> String {
    resolve(&ctx.home.join(rel).to_string_lossy().into_owned())
}

fn resolve(p: &str) -> String {
    PathBuf::from(p)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(p))
        .to_string_lossy()
        .into_owned()
}

/// `UNKNOWN_PLANNER_FOLDER`.
pub const UNKNOWN_PLANNER_FOLDER: &str = "planner session runs on an unknown config folder";

/// Merge the fetched `routing.status` (an `Option<Value>`; `None` means the
/// status fetch failed, so the caller fails open) with the selected planner
/// strategy's warnings. Returns `None` when the status is missing — this is the
/// fail-open path the guard and status-hook rely on.
pub fn merge_planner_status(
    ctx: &Ctx,
    agent: &str,
    status: Option<Value>,
) -> Option<Value> {
    let strategy = load_strategy(&ctx.pacer_home).ok()?;
    let (_, selected_warnings) = planner_session_strategy(ctx, &strategy, agent);
    let mut st = status?;
    let existing_warnings = st
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let merged: Vec<Value> = existing_warnings
        .into_iter()
        .chain(selected_warnings.iter().map(|w| json!(w)))
        .collect();
    if !merged.is_empty() {
        let obj = st.as_object_mut().unwrap();
        obj.insert("warnings".into(), Value::Array(merged));
    }
    Some(st)
}