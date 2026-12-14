use crate::{
    invalid,
    jobs::{Progress, step},
};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    fsutil::{read_json, write_json_atomic},
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::hosts;
use pacer_ssh::{
    HostTarget, Op,
    management::{HostRunner, ManagementHost},
};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) fn tasks(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    TaskStore::open(&ctx.pacer_home)
        .and_then(|mut store| store.list(&TaskFilter::default()))
        .map_err(|e| invalid(e.to_string()))
}
pub fn configured(ctx: &Ctx, alias: &str) -> Result<Value, CoreError> {
    load_strategy(&ctx.pacer_home)?["hosts"]
        .get(alias)
        .cloned()
        .ok_or_else(|| invalid(format!("unknown host {alias}")))
}
fn target(alias: &str, host: &Value) -> Result<HostTarget, CoreError> {
    HostTarget::new(alias, host["ssh"].as_str().unwrap_or(alias))
        .map_err(|_| invalid("invalid SSH target"))
}
fn git(repo: &str, args: &[&str]) -> String {
    pacer_repos::git_read_unmarked(repo, args, Duration::from_secs(10))
        .filter(|(code, _)| *code == 0)
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default()
}
pub(crate) fn local(repo: &str) -> Value {
    json!({"origin":git(repo,&["remote","get-url","origin"]),"name":git(repo,&["config","user.name"]),"email":git(repo,&["config","user.email"])})
}
fn facts(r: pacer_ssh::RunResult) -> Value {
    let mut facts = serde_json::Map::new();
    for line in r.stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            facts.insert(key.into(), value.into());
        }
    }
    json!({"ok":r.ok(),"facts":facts})
}
fn probe(runner: &dyn HostRunner, target: &HostTarget, op: &Op) -> Value {
    runner
        .run(target, op)
        .map(facts)
        .unwrap_or_else(|_| json!({"ok":false,"facts":{}}))
}
pub(crate) fn prepare_check(
    ctx: &Ctx,
    alias: &str,
    repo: Option<&str>,
) -> Result<Value, CoreError> {
    let strategy = load_strategy(&ctx.pacer_home)?;
    let host = configured(ctx, alias)?;
    let cwd = std::env::current_dir().map_err(|e| invalid(e.to_string()))?;
    let local = local(repo.unwrap_or(cwd.to_str().unwrap_or("")));
    let key = hosts::repo_key(local["origin"].as_str().unwrap_or(""));
    if repo.is_some() && key.as_ref().is_none_or(|k| host["repos"].get(k).is_none()) {
        return Err(invalid(format!("repo not mapped on {alias}")));
    }
    let runners = strategy["runners"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, v)| v.clone())
        .collect::<Vec<_>>();
    Ok(json!({"alias":alias,"host":host,"local":local,"runners":runners,"repo":repo}))
}
pub fn check(ctx: &Ctx, alias: &str, repo: Option<&str>) -> Result<Value, CoreError> {
    check_progress(ctx, alias, repo, None)
}
pub(crate) fn check_progress(
    ctx: &Ctx,
    alias: &str,
    repo: Option<&str>,
    progress: Option<&Progress>,
) -> Result<Value, CoreError> {
    let runner = ManagementHost::new(ctx);
    check_using(ctx, alias, repo, &runner, progress)
}
pub fn check_with(
    ctx: &Ctx,
    alias: &str,
    repo: Option<&str>,
    runner: &dyn HostRunner,
) -> Result<Value, CoreError> {
    check_using(ctx, alias, repo, runner, None)
}
fn check_using(
    ctx: &Ctx,
    alias: &str,
    repo: Option<&str>,
    runner: &dyn HostRunner,
    progress: Option<&Progress>,
) -> Result<Value, CoreError> {
    let mut c = prepare_check(ctx, alias, repo)?;
    step(progress, "start", "ssh", None);
    let host = c["host"].clone();
    let target = target(alias, &host)?;
    c["probe"] = probe(runner, &target, &Op::Probe);
    if c["probe"]["ok"] == true {
        let mut homes = serde_json::Map::new();
        for (account, cfg) in host["accounts"].as_object().into_iter().flatten() {
            homes.insert(
                account.clone(),
                probe(
                    runner,
                    &target,
                    &Op::CheckHome {
                        path: cfg["home"].as_str().unwrap_or("").into(),
                    },
                )["ok"]
                    .clone(),
            );
        }
        c["accountHomes"] = homes.into();
        let selected =
            repo.and_then(|_| hosts::repo_key(c["local"]["origin"].as_str().unwrap_or("")));
        let mut probes = serde_json::Map::new();
        for (key, path) in host["repos"].as_object().into_iter().flatten() {
            if selected.as_ref().is_some_and(|k| k != key) {
                continue;
            }
            let path = path.as_str().unwrap_or("");
            probes.insert(
                path.into(),
                probe(runner, &target, &Op::CheckRepo { path: path.into() }),
            );
        }
        c["repoProbes"] = probes.into();
    }
    if c["probe"]["ok"] == true {
        let strategy = load_strategy(&ctx.pacer_home)?;
        let mut seen = std::collections::HashSet::new();
        for runner_cfg in c["runners"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["host"] == alias && r["agent"] == "codex")
        {
            if let Some(name) = runner_cfg["account"]
                .as_str()
                .filter(|name| seen.insert((*name).to_owned()))
            {
                crate::usage::probe(ctx, &host, &strategy["accounts"][name], runner, &target);
            }
        }
    }
    let decision = hosts::check(&c);
    for event in decision["steps"].as_array().into_iter().flatten() {
        step(
            progress,
            event["type"].as_str().unwrap_or(""),
            event["name"].as_str().unwrap_or(""),
            event["detail"].as_str(),
        );
    }
    let result = decision["result"].clone();
    if result.is_null() {
        return Err(invalid("host check failed"));
    }
    // Serialize aliases so simultaneous checks never overwrite each other's stored report.
    let path = ctx.pacer_home.join("state/host-checks.json");
    with_lock(ctx,"host-checks",LockOptions::default(),|| {
        let mut stored: Value = read_json(&path).unwrap_or(json!({}));
        stored[alias] = json!({"at":ctx.now,"ok":result["ok"],"checks":result["checks"],"facts":result["facts"]});
        write_json_atomic(&path,&stored)
    }).map_err(|e| invalid(e.to_string()))?.map_err(|e|invalid(e.to_string()))?;
    Ok(result)
}

/// Captured before queuing: capability includes the exact host mapping and local identity.
pub(crate) fn setup_plan(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let alias = params["alias"].as_str().unwrap_or("");
    if params["consent"] != true {
        return Err(invalid("host repo setup requires consent: true"));
    }
    let host = configured(ctx, alias)?;
    let key = params["key"].as_str().unwrap_or("").to_lowercase();
    if !hosts::canonical(&key) || host["repos"].get(&key).is_none() {
        return Err(invalid(format!("repo not mapped on {alias}")));
    }
    let mut candidates = vec![
        std::env::current_dir()
            .map_err(|e| invalid(e.to_string()))?
            .to_string_lossy()
            .into_owned(),
    ];
    candidates.extend(
        tasks(ctx)?
            .iter()
            .filter_map(|t| t["brief"]["repo"].as_str().map(str::to_owned)),
    );
    for repo in candidates {
        let local = local(&repo);
        if hosts::repo_key(local["origin"].as_str().unwrap_or("")).as_deref() != Some(&key) {
            continue;
        }
        // Fail before any SSH, including a clone, when identity cannot be installed.
        if params["identity"] != false
            && (local["name"].as_str().unwrap_or("").is_empty()
                || local["email"].as_str().unwrap_or("").is_empty())
        {
            return Err(invalid("local repo needs user.name and user.email"));
        }
        return Ok(
            json!({"alias":alias,"key":key,"repo":repo,"local":local,"host":host,"options":params}),
        );
    }
    Err(invalid("local repo checkout not found").hint(
        "Run pacer host setup from the local checkout, or delegate a task for that repo first.",
    ))
}
fn unchanged(ctx: &Ctx, plan: &Value) -> Result<(), CoreError> {
    let host = configured(ctx, plan["alias"].as_str().unwrap_or(""))?;
    let now = local(plan["repo"].as_str().unwrap_or(""));
    let key = plan["key"].as_str().unwrap_or("");
    let original = &plan["host"];
    if host["ssh"] != original["ssh"]
        || host["repos"][key] != original["repos"][key]
        || host["paused"].as_bool().unwrap_or(false)
            != original["paused"].as_bool().unwrap_or(false)
        || now != plan["local"]
    {
        return Err(CoreError::new(
            Code::CapabilityDenied,
            "configured clone changed after consent",
        ));
    }
    Ok(())
}
pub(crate) fn setup_progress(
    ctx: &Ctx,
    plan: &Value,
    progress: Option<&Progress>,
) -> Result<Value, CoreError> {
    unchanged(ctx, plan)?;
    let alias = plan["alias"].as_str().unwrap_or("");
    let key = plan["key"].as_str().unwrap_or("");
    let path = plan["host"]["repos"][key].as_str().unwrap_or("");
    let target = target(alias, &plan["host"])?;
    let runner = ManagementHost::new(ctx);
    if plan["options"]["clone"] != false {
        step(progress, "start", "Clone", None);
        let checkout = probe(&runner, &target, &Op::CheckRepo { path: path.into() });
        let exists = checkout["facts"]["exists"].as_str();
        if !matches!(exists, Some("0" | "1")) {
            return Err(invalid(format!("host {alias} unreachable")));
        }
        if exists == Some("0") {
            refuse_paused(plan)?;
            unchanged(ctx, plan)?;
            let r = runner.run(
                &target,
                &Op::Clone {
                    path: path.into(),
                    url: plan["local"]["origin"].as_str().unwrap_or("").into(),
                },
            );
            if !r.is_ok_and(|r| r.ok()) {
                return Err(invalid(format!("clone failed on {alias}")));
            }
            step(progress, "pass", "Clone", None);
        } else {
            step(progress, "skip", "Clone", Some("checkout already exists"));
        }
    } else {
        step(progress, "skip", "Clone", None);
    }
    if plan["options"]["identity"] != false {
        step(progress, "start", "Set identity", None);
        refuse_paused(plan)?;
        unchanged(ctx, plan)?;
        let r = runner.run(
            &target,
            &Op::SetIdentity {
                path: path.into(),
                name: plan["local"]["name"].as_str().unwrap_or("").into(),
                email: plan["local"]["email"].as_str().unwrap_or("").into(),
            },
        );
        if !r.is_ok_and(|r| r.ok()) {
            return Err(invalid(format!("identity setup failed on {alias}")));
        }
        step(progress, "pass", "Set identity", None);
    } else {
        step(progress, "skip", "Set identity", None);
    }
    step(progress, "start", "Check", None);
    let result = check(ctx, alias, plan["repo"].as_str())?;
    if result["ok"] == true {
        step(progress, "pass", "Check", None);
    } else {
        let detail = result["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["ok"] != true)
            .map(|c| {
                format!(
                    "{}: {}",
                    c["name"].as_str().unwrap_or(""),
                    c["detail"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        step(progress, "fail", "Check", Some(&detail));
    }
    Ok(result)
}

pub fn clean(ctx: &Ctx, alias: &str, dry: bool) -> Result<Value, CoreError> {
    let host = configured(ctx, alias)?;
    let target = target(alias, &host)?;
    let runner = ManagementHost::new(ctx);
    let mut worktrees = vec![];
    let mut removed = vec![];
    let mut kept = vec![];
    for task in tasks(ctx)? {
        let run = &task["run"];
        if run["host"] != alias || run["mode"] != "new" {
            continue;
        }
        let repo = task["brief"]["repo"].as_str().unwrap_or("");
        let local = local(repo);
        let received = pacer_config_ops::host_check_clean_setup_ops::transferred(&task);
        let held = review_held(ctx, &task)?;
        let mut c = json!({"alias":alias,"host":host,"tasks":[task],"dryRun":true,"local":local,
            "transferred":{task["id"].as_str().unwrap_or(""):received},"held":if held {vec![task["id"].clone()]} else {vec![]}});
        let preview = hosts::clean(&c);
        worktrees.extend(
            preview["worktrees"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        if dry {
            continue;
        }
        let id = task["id"].as_str().unwrap_or("");
        c["dryRun"] = false.into();
        let decision = hosts::clean(&c);
        if decision["removed"]
            .as_array()
            .is_some_and(|a| a.contains(&task["id"]))
        {
            let key = hosts::repo_key(local["origin"].as_str().unwrap_or("")).unwrap_or_default();
            // Revalidate the in-process cleanup capability immediately before a write.
            let fresh = tasks(ctx)?.into_iter().find(|t| t["id"] == task["id"]);
            let allowed = fresh.as_ref() == Some(&task)
                && cleanup_paths(&task)
                && cleanup_branch(&task)
                && self::local(repo)["origin"] == local["origin"]
                && configured(ctx, alias)?["ssh"] == host["ssh"]
                && configured(ctx, alias)?["repos"][&key] == host["repos"][&key]
                && pacer_config_ops::host_check_clean_setup_ops::transferred(&task)
                && !review_held(ctx, &task)?;
            let result = allowed
                && runner
                    .run(
                        &target,
                        &Op::Clean {
                            worktree: run["remoteWorktree"].as_str().unwrap_or("").into(),
                            run_dir: run["remoteDir"].as_str().unwrap_or("").into(),
                            checkout: host["repos"][&key].as_str().unwrap_or("").into(),
                            task: id.into(),
                            delete_branch: run["remoteBranch"]
                                .as_str()
                                .unwrap_or(&format!("pacer/{id}"))
                                .into(),
                            force: false,
                        },
                    )
                    .is_ok_and(|r| r.ok());
            if result {
                removed.push(task["id"].clone());
            } else {
                kept.push(json!({"id":id,"reason":"remote cleanup failed"}));
            }
        } else {
            kept.extend(decision["kept"].as_array().into_iter().flatten().cloned());
        }
    }
    Ok(if dry {
        json!({"worktrees":worktrees})
    } else {
        json!({"removed":removed,"kept":kept})
    })
}
fn review_held(ctx: &Ctx, task: &Value) -> Result<bool, CoreError> {
    if !task["review"].is_null() || !task["retriedBy"].is_null() {
        return Ok(false);
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| invalid(e.to_string()))?;
    let db = store.connection().map_err(|e| invalid(e.to_string()))?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='workflow_runs')",[],|r|r.get(0)).unwrap_or(false);
    if !exists {
        return Ok(false);
    }
    let read_error = |_| invalid("cannot establish workflow review holds");
    let id = task["id"].as_str().unwrap_or("");
    let mut conflicts = db
        .prepare("SELECT conflict FROM workflow_runs WHERE status IN ('running','waiting')")
        .map_err(read_error)?;
    let rows = conflicts
        .query_map([], |r| r.get::<_, Option<String>>(0))
        .map_err(read_error)?;
    for row in rows {
        if let Some(text) = row.map_err(read_error)? {
            let entries: Value = serde_json::from_str(&text)
                .map_err(|_| invalid("cannot establish workflow review holds"))?;
            if entries
                .as_array()
                .into_iter()
                .flatten()
                .any(|e| e["taskId"] == id || e["resolutionTaskId"] == id)
            {
                return Ok(true);
            }
        }
    }
    if matches!(task["state"].as_str(), Some("failed" | "stopped" | "limit")) {
        return Ok(false);
    }
    let mut steps = db.prepare("SELECT s.step_id,s.branch,s.status,s.result,COALESCE((SELECT def FROM workflow_defs d WHERE d.id=r.workflow AND d.version=r.version),(SELECT def FROM workflow_defs d WHERE d.id=r.workflow ORDER BY version DESC LIMIT 1)) FROM workflow_steps s JOIN workflow_runs r ON r.id=s.run_id WHERE s.task_id=?1 AND r.status IN ('running','waiting')").map_err(read_error)?;
    let rows = steps
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(read_error)?;
    for row in rows {
        let (step, branch, state, result, definition) = row.map_err(read_error)?;
        if state != "waiting" || result.is_none() {
            continue;
        }
        let Some(definition) = definition else {
            continue;
        };
        let definition: Value = serde_json::from_str(&definition)
            .map_err(|_| invalid("cannot establish workflow review holds"))?;
        let step = &definition["steps"][&step];
        let step = if step["type"] == "agent" {
            step
        } else if step["type"] == "fanout" && branch.is_some() {
            &step["each"]
        } else {
            continue;
        };
        if matches!(step["role"].as_str(), Some("orchestrator" | "reviewer"))
            || step["code"] == false
        {
            continue;
        }
        if step["code"] == true
            || matches!(
                step["kind"].as_str(),
                Some(
                    "boilerplate"
                        | "tests"
                        | "rename"
                        | "migration"
                        | "feature"
                        | "debug"
                        | "refactor"
                        | "performance"
                        | "docs"
                        | "unfamiliar-code"
                )
            )
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn refuse_paused(plan: &Value) -> Result<(), CoreError> {
    if plan["host"]["paused"] == true {
        return Err(CoreError::new(
            Code::CapabilityDenied,
            "configured host mutation changed or was not issued",
        ));
    }
    Ok(())
}
/// The capability pins the same run/worktree layout as host-clean-issuer.ts.
fn cleanup_paths(task: &Value) -> bool {
    use std::path::{Component, Path};
    let run = &task["run"];
    let Some(attempt) = run["attempt"]
        .as_u64()
        .filter(|v| *v >= 1 && *v <= 9_007_199_254_740_991)
    else {
        return false;
    };
    let id = task["id"].as_str().unwrap_or("");
    let dir = run["remoteDir"].as_str().unwrap_or("");
    let worktree = Path::new(run["remoteWorktree"].as_str().unwrap_or(""));
    let Some((home, tail)) = dir.split_once("/.pacer-remote/runs/") else {
        return false;
    };
    Path::new(task["brief"]["repo"].as_str().unwrap_or("")).is_absolute()
        && Path::new(home).is_absolute()
        && worktree.is_absolute()
        && !Path::new(dir)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        && !worktree
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        && tail == format!("{id}/{attempt}")
        && worktree
            .file_name()
            .is_some_and(|n| n == format!("{id}-{attempt}").as_str())
        && worktree.parent().and_then(Path::parent)
            == Some(Path::new(home).join(".pacer-remote/worktrees").as_path())
}

#[cfg(test)]
mod tests;

/// A received branch belongs only to this task and its current attempt (TS clean issuer).
fn cleanup_branch(task: &Value) -> bool {
    let id = task["id"].as_str().unwrap_or("");
    let base = format!("pacer/{id}");
    let retry = format!("{base}-{}", task["run"]["attempt"]);
    let branch = match &task["run"]["remoteBranch"] {
        Value::Null => base.as_str(),
        Value::String(branch) => branch.as_str(),
        _ => return false,
    };
    branch == base || branch == retry
}

/// CLI setup confirmation, ported from `confirmSetup`. Capture the host mapping
/// and local identity before asking, then reuse the normal drift-checked setup.
pub fn confirm_setup(
    ctx: &Ctx,
    alias: &str,
    repo: &str,
    mut confirm: impl FnMut(&str) -> bool,
) -> Result<Value, CoreError> {
    let host = configured(ctx, alias)?;
    let local = local(repo);
    let key = hosts::repo_key(local["origin"].as_str().unwrap_or(""))
        .filter(|key| host["repos"][key].is_string())
        .ok_or_else(|| invalid(format!("repo not mapped on {alias}")))?;
    let path = host["repos"][&key].as_str().unwrap_or("");
    let runner = ManagementHost::new(ctx);
    let target_host = target(alias, &host)?;
    let checkout = probe(&runner, &target_host, &Op::CheckRepo { path: path.into() });
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    if !matches!(checkout["facts"]["exists"].as_str(), Some("0" | "1")) {
        return Err(invalid(format!("host {alias} unreachable")));
    }
    let target_path = path
        .strip_prefix("~/")
        .map(|p| format!("\"$HOME\"/{}", quote(p)))
        .unwrap_or_else(|| quote(path));
    let clone = checkout["facts"]["exists"] != "1"
        && confirm(&format!(
            "Run on {alias}: git clone -- {} {target_path}?",
            quote(local["origin"].as_str().unwrap_or(""))
        ));
    let name = local["name"].as_str().unwrap_or("");
    let email = local["email"].as_str().unwrap_or("");
    if name.is_empty() || email.is_empty() {
        return Err(invalid("local repo needs user.name and user.email"));
    }
    let identity = confirm(&format!(
        "Set repo-local identity on {alias} to {name} <{email}>?"
    ));
    let plan = json!({"alias":alias,"key":key,"repo":repo,"local":local,"host":host,"options":{"clone":clone,"identity":identity,"consent":true}});
    setup_progress(ctx, &plan, None)
}
