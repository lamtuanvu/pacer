//! Workflow and run verbs are argument adapters over the existing operation registry.
use crate::{error::CliError, invocation::Invocation};
use pacer_foundation::{Ctx, api::Code};
use serde_json::{Value, json};
mod render;
pub use render::{terminal_json, text};

pub(crate) fn call(inv: &mut Invocation<'_>, op: &str, params: Value) -> Result<Value, CliError> {
    use pacer_server::caller_role::{Caller, StoreCaller};
    let ctx = Ctx::with(
        inv.env.home.clone(),
        inv.env.pacer_home.clone(),
        inv.env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    );
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    let ports = StoreCaller {
        ctx: &ctx,
        cwd: cwd.clone(),
    };
    Caller {
        env: &ctx.env,
        ports: &ports,
        grants: &pacer_hooks::NoopGrant,
    }
    .check(op, &params)
    .map_err(CliError::from)?;
    let executor = crate::caller_policy::executor_session(inv.env, &cwd);
    // Plain/strict step reports and plain participant reads retain their identity in-process.
    // Run grants always use their authenticated HTTP connection.
    if inv.env.run_grant.is_none()
        && (matches!(
            op,
            "step.result" | "step.artifact" | "question.ask" | "task.ask"
        ) || (executor && crate::client::RUN_READ_OPS.contains(&op)))
    {
        return crate::client::local_call(inv.env, op, params);
    }
    inv.call(op, params)
}

pub(crate) fn emit(
    inv: &mut Invocation<'_>,
    result: &Value,
    plain: String,
) -> Result<i32, CliError> {
    let shown = if inv.args.has("json") {
        terminal_json(result, true)
    } else {
        text(&plain)
    };
    if !shown.is_empty() {
        inv.io.line(&shown);
    }
    Ok(0)
}
pub(crate) fn read(path: &str) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|e| CliError::invalid(e.to_string()))
}
fn required(inv: &Invocation<'_>, key: &str) -> Result<String, CliError> {
    inv.args
        .flag(key)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| CliError::invalid(crate::help::usage_line(inv.verb)))
}
fn revision(inv: &mut Invocation<'_>, id: &str) -> Result<Value, CliError> {
    Ok(call(inv, "run.get", json!({"id":id}))?["run"]["rev"].clone())
}
fn number(value: &str) -> Value {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map_or(Value::Null, |n| json!(n))
}

pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let sub = inv.verb.path.get(1).copied().unwrap_or("");
    let p = inv.args.positionals.clone();
    let id = p.first().map(String::as_str).unwrap_or_default();
    if sub == "start" {
        let brief = required(inv, "brief")?;
        let repo = match inv.args.flag("repo") {
            Some(repo) => repo.to_owned(),
            None => {
                let output = std::process::Command::new("git")
                    .args(["rev-parse", "--show-toplevel"])
                    .output()
                    .map_err(|e| CliError::invalid(e.to_string()))?;
                let top = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !output.status.success() || top.is_empty() {
                    return Err(CliError::invalid(
                        "no --repo given and the current directory is not a git repository",
                    ));
                }
                top
            }
        };
        if inv.args.flag("publish").is_some_and(|v| v != "draft") {
            return Err(CliError::invalid("--publish accepts only draft"));
        }
        if inv
            .args
            .flag("priority")
            .is_some_and(|v| !["urgent", "normal", "background"].contains(&v))
        {
            return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
        }
        let repo = pacer_workflow_run::ops::absolute_repo(
            &repo,
            &std::env::current_dir().unwrap_or_default(),
        );
        let mut params = json!({"workflow":id,"brief":brief,"repo":repo});
        for key in ["title", "priority", "publish"] {
            if let Some(v) = inv.args.flag(key) {
                params[key] = json!(v);
            }
        }
        let r = call(inv, "run.start", params)?;
        let extra = match r["priority"].as_str() {
            Some(v) if v != "normal" => format!("  {v}"),
            _ => String::new(),
        };
        return emit(
            inv,
            &r,
            format!(
                "{}  {}{extra}",
                render::s(&r, "id"),
                render::s(&r, "status")
            ),
        );
    }
    if sub == "list" {
        let params = inv
            .args
            .flag("status")
            .map_or(json!({}), |v| json!({"status":v}));
        let r = call(inv, "run.list", params)?;
        let plain = r
            .as_array()
            .map(|rows| rows.iter().map(render::list).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        return emit(inv, &r, plain);
    }
    if sub == "show" {
        let r = call(inv, "run.get", json!({"id":id}))?;
        if inv.args.has("json") {
            return emit(inv, &r, String::new());
        }
        let questions = match call(inv, "question.list", json!({"run":id,"status":"open"})) {
            Ok(q) => q,
            Err(e)
                if (inv.env.executor()
                    || inv.env.work_grant.is_some()
                    || inv.env.run_grant.is_some())
                    && matches!(e.code, Code::NotAllowed | Code::NotFound) =>
            {
                json!([])
            }
            Err(e) => return Err(e),
        };
        return emit(inv, &r, render::show(&r, &questions));
    }
    if sub == "graph" {
        let got = call(inv, "run.get", json!({"id":id}))?;
        let version = inv
            .args
            .flag("version")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite());
        let graphs: Vec<Value> = got["graphs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| version.is_none_or(|n| g["version"].as_f64() == Some(n)))
            .cloned()
            .collect();
        let plain = if graphs.is_empty() {
            "(no graphs)".into()
        } else {
            graphs
                .iter()
                .map(|g| {
                    format!(
                        "{id}  {}#{}@v{}  {}  {} steps",
                        render::s(g, "stepId"),
                        g["attempt"],
                        g["version"],
                        render::s(g, "status"),
                        g["stepCount"]
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        return emit(inv, &json!(graphs), plain);
    }
    if sub == "submit-graph" {
        let file = required(inv, "file")?;
        let id = required(inv, "id")?;
        let step = required(inv, "step")?;
        let r = call(
            inv,
            "run.submit_graph",
            json!({"id":id,"step":step,"source":read(&file)?}),
        )?;
        if !inv.args.has("json") && r["ok"] != true {
            return Err(CliError::invalid(format!(
                "graph rejected ({})",
                terminal_json(&r["errors"], false)
            )));
        }
        return emit(inv, &r, format!("{id}  graph v{} submitted", r["version"]));
    }
    if sub == "decide" {
        if let Some(raw) = inv.args.flag("json").filter(|s| !s.is_empty()) {
            let mut body: Value = serde_json::from_str(raw)
                .map_err(|_| CliError::invalid("--json needs one JSON object as its value"))?;
            if !body.is_object() {
                return Err(CliError::invalid("--json must carry a JSON object"));
            }
            if body["kind"] != "summary" {
                return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
            }
            if body["id"].as_str().is_none_or(str::is_empty) {
                body["id"] = json!(id);
            }
            if body["id"].as_str().is_none_or(str::is_empty) {
                return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
            }
            let r = call(inv, "run.decide", body)?;
            inv.io.line(&terminal_json(&r, true));
            return Ok(0);
        }
        if p.len() < 3 {
            return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
        }
        let reason = required(inv, "reason")?;
        let r = call(
            inv,
            "run.decide",
            json!({"id":id,"step":p[1],"choice":p[2..].join(" "),"reason":reason}),
        )?;
        return emit(
            inv,
            &r,
            format!("{}  decided {}", render::s(&r, "id"), p[1]),
        );
    }
    if sub == "choose" {
        let reason = required(inv, "reason")?;
        let r = call(
            inv,
            "run.choose",
            json!({"id":id,"step":p[1],"workflow":p[2],"reason":reason}),
        )?;
        return emit(inv, &r, format!("{}  chose {}", render::s(&r, "id"), p[2]));
    }
    if sub == "seen" {
        let r = call(inv, "run.seen", json!({"id":id}))?;
        return emit(inv, &r, format!("{}  seen", render::s(&r, "id")));
    }
    let op = match sub {
        "answer" => "run.answer",
        "stop" => "run.stop",
        "retry-orchestrator" => "run.retry_orchestrator",
        "sync" => "run.sync_base",
        "publish" => "run.publish",
        "cleanup" => "run.cleanup",
        "auto" => "run.set_auto",
        "planner" => "run.set_planner",
        "budget" => "run.set_budget",
        "priority" => "run.set_priority",
        "pause" => "run.pause",
        "resume" => "run.resume",
        _ => return Err(CliError::invalid(crate::help::usage_line(inv.verb))),
    };
    let mut params = json!({"id":id});
    match sub {
        "answer" => {
            params["step"] = json!(p[1]);
            params["answer"] = json!(p[2..].join(" "));
        }
        "publish" => {
            let title = required(inv, "title")?;
            let file = required(inv, "body-file")?;
            let body = read(&file)?;
            if body.len() > 60 * 1024 {
                return Err(CliError::invalid("body exceeds 60 KiB"));
            }
            params["title"] = json!(title);
            params["body"] = json!(body);
            params["draft"] = json!(inv.args.has("draft"));
        }
        "cleanup" => {
            if inv.args.has("delete-branch") && !inv.args.has("yes") {
                return Err(CliError::invalid(
                    "deleting the local run branch needs --yes",
                ));
            }
            params["delete_branch"] = json!(inv.args.has("delete-branch"));
        }
        "auto" => {
            if !["on", "off"].contains(&p[1].as_str()) {
                return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
            }
            params["auto"] = json!(p[1] == "on");
        }
        "planner" => params["planner"] = json!(p[1]),
        "priority" => {
            if !["urgent", "normal", "background"].contains(&p[1].as_str()) {
                return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
            }
            params["priority"] = json!(p[1]);
        }
        "budget" => {
            if !inv.args.has("turns") && !inv.args.has("messages") {
                return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
            }
            for (flag, key) in [
                ("turns", "orchestrator_turns"),
                ("messages", "message_turns"),
            ] {
                if let Some(v) = inv.args.flag(flag) {
                    params[key] = number(v);
                }
            }
        }
        _ => {}
    }
    params["expect_rev"] = revision(inv, id)?;
    let r = call(inv, op, params)?;
    let rid = render::s(&r, "id");
    let plain = match sub {
        "answer" | "stop" => format!(
            "{rid}  {}{}",
            render::s(&r, "status"),
            render::suffix(&r, "reason")
        ),
        "retry-orchestrator" => format!("{rid}  planner will be retried"),
        "sync" => {
            if r["ok"] == true {
                format!("{id}  synced")
            } else {
                format!("{id}  sync conflict  {}", render::s(&r, "resolution_task"))
            }
        }
        "publish" => format!("{id}  {}", render::s(&r, "pr_url")),
        "cleanup" => format!(
            "{id}  cleaned{}",
            r["deleted_branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map_or(String::new(), |v| format!("; deleted {v}"))
        ),
        "auto" => format!("{rid}  auto {}", p[1]),
        "planner" => format!("{rid}  planner {} (next turn)", p[1]),
        "priority" => format!("{rid}  priority {}", p[1]),
        "budget" => format!("{rid}  budget updated"),
        _ => format!("{rid}  {sub}{}", render::suffix(&r, "pausedReason")),
    };
    let code = if sub == "sync" && r["ok"] != true {
        1
    } else {
        0
    };
    emit(inv, &r, plain)?;
    Ok(code)
}

pub fn workflow(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let sub = inv.verb.path.get(1).copied().unwrap_or("");
    let params = if sub == "list" {
        json!({})
    } else if ["validate", "add"].contains(&sub) {
        let file = inv.args.pos(0).unwrap_or_default();
        json!({"source":std::fs::read_to_string(file).map_err(|_| CliError::invalid(format!("cannot read workflow file: {file}")))?})
    } else {
        return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
    };
    let r = call(inv, &format!("workflow.{sub}"), params)?;
    if inv.args.has("json") {
        return emit(inv, &r, String::new());
    }
    if sub == "validate" {
        if r["ok"] != true {
            for e in r["errors"].as_array().into_iter().flatten() {
                inv.io.error_line(&format!(
                    "{}: {}",
                    render::s(e, "path"),
                    render::s(e, "message")
                ));
            }
            return Ok(1);
        }
        return emit(inv, &r, "ok".into());
    }
    let plain = if sub == "add" {
        format!(
            "{}@{} {}",
            render::s(&r, "id"),
            r["version"],
            if r["created"] == true {
                "installed"
            } else {
                "already installed"
            }
        )
    } else {
        r.as_array()
            .into_iter()
            .flatten()
            .map(|d| {
                format!(
                    "{}@{}{}",
                    render::s(d, "id"),
                    d["version"],
                    render::suffix(d, "title")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    emit(inv, &r, plain)
}

pub fn step(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let sub = inv.verb.path.get(1).copied().unwrap_or("");
    let p = inv.args.positionals.clone();
    if sub == "result" {
        if inv.args.has("json") == inv.args.has("file") {
            return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
        }
        let raw = match inv.args.flag("json") {
            Some(v) => v.to_owned(),
            None => read(inv.args.flag("file").unwrap_or_default()).map_err(|_| {
                CliError::invalid(format!(
                    "--file is not readable JSON: {}",
                    inv.args.flag("file").unwrap_or_default()
                ))
            })?,
        };
        let result: Value = serde_json::from_str(&raw).map_err(|_| {
            CliError::invalid(if inv.args.has("json") {
                "--json needs one JSON object as its value".into()
            } else {
                format!(
                    "--file is not readable JSON: {}",
                    inv.args.flag("file").unwrap_or_default()
                )
            })
        })?;
        if !result.is_object() {
            return Err(CliError::invalid("--json must carry a JSON object"));
        }
        let r = call(inv, "step.result", json!({"result":result}))?;
        inv.io.line(&terminal_json(&r, true));
        return Ok(0);
    }
    if sub == "artifact" {
        let label = required(inv, "label")?;
        let path = std::path::absolute(&p[0]).map_err(|e| CliError::invalid(e.to_string()))?;
        let r = call(inv, "step.artifact", json!({"path":path,"label":label}))?;
        return emit(
            inv,
            &r,
            format!("{}  {}", render::s(&r, "id"), render::s(&r, "label")),
        );
    }
    if !["skip", "retry"].contains(&sub) {
        return Err(CliError::invalid(crate::help::usage_line(inv.verb)));
    }
    let mut params = json!({"id":p[0],"step":p[1]});
    if let Some(branch) = inv.args.flag("branch").filter(|v| !v.is_empty()) {
        params["branch"] = json!(branch);
    }
    if inv.env.run_grant.is_none() {
        params["expect_rev"] = revision(inv, &p[0])?;
    }
    let r = call(inv, &format!("step.{sub}"), params)?;
    let action = &r["action"];
    let named_step = action["step"].as_str().unwrap_or(&p[1]);
    let branch = action["branch"]
        .as_str()
        .or(inv.args.flag("branch"))
        .filter(|v| !v.is_empty());
    let named = format!(
        "{named_step}{}",
        branch.map_or(String::new(), |v| format!("/{v}"))
    );
    let mode = action["mode"].as_str().unwrap_or(sub);
    emit(
        inv,
        &r,
        format!(
            "{}  {} {named}",
            render::s(&r, "id"),
            if mode == "dismiss" {
                "Failure dismissed"
            } else {
                mode
            }
        ),
    )
}

pub const WORDS: &[crate::table::Arg] = &[crate::table::Arg {
    variadic: true,
    ..crate::table::Arg::optional("args", "arguments")
}];
pub const DECIDE_FLAGS: &[crate::table::Flag] = &[
    crate::table::Flag {
        kind: crate::table::Kind::OptionalValue {
            default: "",
            choices: &[],
        },
        ..crate::table::Flag::valued("json", "[<object>]", "JSON summary or JSON output")
    },
    crate::table::Flag::valued("reason", "<text>", "decision reason"),
];
