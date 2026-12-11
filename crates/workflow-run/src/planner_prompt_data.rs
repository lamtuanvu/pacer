//! Durable, owning-run prompt inputs; only definition-authored step text is instruction.
use crate::{
    db,
    model::{RunRow, StepKey, StepRow, step_wake_ref},
    planner_prompt::{cap, fence},
};
use pacer_foundation::api::CoreError;
use pacer_workflow::{
    defs::internal,
    schema::{AgentRole, StepDef},
    template::{RenderScope, render_prompt_with_nonce},
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

pub(super) fn tree_steps(conn: &Connection, root: &str) -> Result<Vec<StepRow>, CoreError> {
    let mut stmt = conn.prepare("WITH RECURSIVE tree(id) AS (SELECT ?1 UNION SELECT r.id FROM workflow_runs r JOIN tree t ON r.parent_run_id = t.id) SELECT s.* FROM workflow_steps s JOIN tree t ON s.run_id = t.id ORDER BY started_at, run_id, step_id, attempt, branch").map_err(internal)?;
    stmt.query_map([root], StepRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

fn questions(conn: &Connection, run: &str) -> Result<Vec<Value>, CoreError> {
    let mut stmt = conn
        .prepare("SELECT * FROM workflow_questions WHERE run_id = ? ORDER BY created_at, rowid")
        .map_err(internal)?;
    stmt.query_map([run], |r| {
        let mut q = serde_json::Map::new();
        for (column, key) in [
            ("id", "id"),
            ("step_id", "stepId"),
            ("branch", "branch"),
            ("asker_kind", "askerKind"),
            ("text", "text"),
            ("answer_type", "answerType"),
            ("blocks", "blocks"),
            ("answerer", "answerer"),
            ("status", "status"),
        ] {
            if let Some(v) = r.get::<_, Option<String>>(column)? {
                q.insert(key.into(), json!(v));
            }
        }
        for (column, key) in [
            ("options", "options"),
            ("recommended", "recommended"),
            ("suggested", "suggested"),
            ("answer", "answer"),
        ] {
            if let Some(v) = r.get::<_, Option<String>>(column)? {
                q.insert(key.into(), serde_json::from_str(&v).unwrap_or(json!(v)));
            }
        }
        q.insert("attempt".into(), json!(r.get::<_, i64>("attempt")?));
        q.insert("rev".into(), json!(r.get::<_, i64>("rev")?));
        Ok(Value::Object(q))
    })
    .map_err(internal)?
    .collect::<Result<_, _>>()
    .map_err(internal)
}

pub(super) fn wake_payload(
    conn: &Connection,
    root: &RunRow,
    steps: &[StepRow],
    cause: &str,
    reference: &str,
    created: f64,
    person: bool,
) -> Result<Value, CoreError> {
    let step = steps.iter().find(|s| {
        step_wake_ref(&s.key) == reference
            || format!("{}#{}", s.key.step_id, s.key.attempt) == reference
    });
    let question_run: Option<String> = if cause == "question" && reference.starts_with("q_") {
        conn.query_row(
            "SELECT run_id FROM workflow_questions WHERE id = ?",
            [reference],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
    } else {
        None
    };
    let owning = question_run
        .as_deref()
        .unwrap_or_else(|| step.map_or(root.id.as_str(), |s| s.key.run_id.as_str()));
    let mut out =
        json!({"cause":cause,"ref":reference,"runId":owning,"createdAt":created,"byPerson":person});
    if cause == "question" {
        let q = questions(conn, owning)?.into_iter().find(|q| {
            q["id"] == reference
                || (q["status"] == "open"
                    && q["askerKind"] == "human_step"
                    && step.is_some_and(|s| {
                        q["stepId"] == s.key.step_id && q["attempt"] == s.key.attempt
                    }))
        });
        if let Some(q) = q {
            out["question"] = q;
        }
    }
    if cause == "review_due"
        && let Some(s) = step
        && let Some(id) = &s.task_id
        && let Some(task) = db::read_task(conn, id)?
    {
        let mut run = db::require_run(conn, owning)?;
        // A chosen child shares its nearest ancestor's run branch.
        let mut seen = std::collections::HashSet::new();
        while run.branch.is_none() && seen.insert(run.id.clone()) {
            let Some(parent) = &run.parent_run_id else {
                break;
            };
            run = db::require_run(conn, parent)?;
        }
        if run.branch.is_none() {
            return Ok(out);
        }
        let worktree = task["worktree"]
            .as_str()
            .or(task["result"]["worktree"].as_str());
        let removed = task["run"]["host"].is_null()
            && worktree.is_some_and(|p| !std::path::Path::new(p).exists());
        let options: Option<String> = conn
            .query_row(
                "SELECT options FROM work_nodes WHERE task_id = ?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        let options: Option<Value> = options
            .map(|v| serde_json::from_str(&v).map_err(internal))
            .transpose()?;
        let exhausted = options.is_some_and(|o| {
            task["attempts"].as_array().map_or(0, Vec::len)
                >= o["maxAttempts"].as_u64().unwrap_or(3) as usize
        });
        let can_continue = task["interactionMode"] != "conversation"
            && (!task["run"]["agentSession"].is_null()
                || task["run"]["executor"]
                    .as_str()
                    .is_some_and(|id| id.contains("opencode"))
                || task["harnessSession"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()));
        let mut review = json!({"taskId":id,"branch":task["branch"].as_str().map(str::to_owned).unwrap_or_else(|| format!("pacer/{id}")),"base":task["baseSha"],"runBranch":run.branch,"canSendBack":can_continue && task["dismissed"] != true && !removed && !exhausted});
        let conflicts: Value = run
            .conflict
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or(Value::Null);
        if let Some(conflict) = conflicts
            .as_array()
            .and_then(|rows| rows.iter().find(|c| c["taskId"] == *id))
        {
            review["mergeConflict"] = conflict["resolutionTaskId"].clone();
        }
        out["review"] = review;
    }
    Ok(out)
}

/// One step.result identity per turn, preserving the old shared task's owner on
/// switch/refusal. Never bind an ordinary agent, a completed result, or a step
/// held by its own unanswered blocking question.
pub(super) fn owning_step(conn: &Connection, root: &RunRow) -> Result<Option<StepKey>, CoreError> {
    let mut steps = tree_steps(conn, &root.id)?;
    steps.sort_by_key(|s| !(s.task_id.is_some() && s.task_id == root.orchestrator_task_id));
    for s in steps {
        if s.status != "running" || s.result.is_some() {
            continue;
        }
        let run = db::require_run(conn, &s.key.run_id)?;
        if run.is_terminal() {
            continue;
        }
        let def = crate::engine::load_def(conn, &run)?;
        if !matches!(def.as_ref().and_then(|d| d.steps.get(&s.key.step_id)),
            Some(StepDef::Agent(a)) if a.role == Some(AgentRole::Orchestrator))
        {
            continue;
        }
        let blocked = questions(conn, &run.id)?.iter().any(|q| {
            q["askerKind"] == "orchestrator"
                && q["stepId"] == s.key.step_id
                && q["attempt"] == s.key.attempt
                && q["branch"].as_str().unwrap_or("") == s.key.branch
                && q["status"] == "open"
                && matches!(q["blocks"].as_str(), Some("step" | "branch"))
        });
        if !blocked {
            return Ok(Some(s.key));
        }
    }
    Ok(None)
}

pub(super) fn open_blocks(
    conn: &Connection,
    root: &RunRow,
    steps: &[StepRow],
    nonce: &str,
) -> Result<Vec<String>, CoreError> {
    let mut candidates: Vec<_> = steps
        .iter()
        .filter(|s| matches!(s.status.as_str(), "running" | "waiting"))
        .collect();
    candidates.sort_by(|a, b| {
        let owns = |s: &StepRow| s.task_id.is_some() && s.task_id == root.orchestrator_task_id;
        owns(b)
            .cmp(&owns(a))
            .then(a.started_at.total_cmp(&b.started_at))
            .then(a.key.run_id.cmp(&b.key.run_id))
            .then(a.key.step_id.cmp(&b.key.step_id))
            .then(a.key.attempt.cmp(&b.key.attempt))
    });
    let mut blocks = Vec::new();
    for s in candidates {
        let run = db::require_run(conn, &s.key.run_id)?;
        let Some(def) = crate::engine::load_def(conn, &run)? else {
            continue;
        };
        let Some(step) = def.steps.get(&s.key.step_id) else {
            continue;
        };
        let qs = questions(conn, &run.id)?;
        let own_question = |q: &&Value| {
            q["askerKind"] == "orchestrator"
                && q["stepId"] == s.key.step_id
                && q["attempt"] == s.key.attempt
                && q["branch"].as_str().unwrap_or("") == s.key.branch
        };
        if qs.iter().filter(own_question).any(|q| {
            q["status"] == "open" && matches!(q["blocks"].as_str(), Some("step" | "branch"))
        }) {
            continue;
        }
        let key = step_wake_ref(&s.key);
        let result = s.result.as_ref().unwrap_or(&Value::Null);
        let block = match step {
            StepDef::Agent(agent) if agent.role == Some(AgentRole::Orchestrator) => {
                let header = format!("## Orchestrator step {key}\nThis block is the step to perform. End with `pacer step result --json '<object>'`.");
                let scope = RenderScope { brief: run.brief.clone(), steps: step_results(conn, &run.id)?, branch: s.branch().map(str::to_owned), run_id: run.id.clone(), step_id: s.key.step_id.clone() };
                let raw = crate::engine::prompt_source(conn, &run, &agent.prompt)?;
                let tpl = cap(&raw, 6144);
                let mut limit = 1024;
                let mut body = render_prompt_with_nonce(&tpl, &scope, Some(limit), nonce);
                while header.len() + body.len() > 8192 && limit > 32 { limit /= 2; body = render_prompt_with_nonce(&tpl, &scope, Some(limit), nonce); }
                if header.len() + body.len() > 8192 {
                    // Last resort keeps every data fence closed: abbreviate the template,
                    // then render again instead of slicing rendered fences.
                    let mut budget = 1024;
                    loop {
                        body = render_prompt_with_nonce(&cap(&tpl, budget), &scope, Some(32), nonce);
                        if header.len() + body.len() <= 8192 || budget <= 32 { break; }
                        budget /= 2;
                    }
                }
                format!("{header}\n{body}")
            }
            StepDef::ChooseWorkflow(choose) if result["childRunId"].as_str().is_none() => format!("## choose_workflow {key}\nThis block is the step to perform. End with `pacer run choose '{}' <step> <workflow> --reason <text>`.\n{}", run.id, cap(&json!({"step":s.key.step_id,"attempt":s.key.attempt,"from":choose.from.as_deref().unwrap_or_default(),"op":"run.choose","runId":run.id}).to_string(), 7000)),
            StepDef::Generate(gen_step) if result["childRunId"].as_str().is_none() && result["choosing"] != true && result["pendingApproval"] != true => {
                let mut payload = json!({"step":s.key.step_id,"attempt":s.key.attempt,"op":"run.submit_graph","runId":run.id,"prompt":crate::engine::prompt_source(conn, &run, &gen_step.prompt)?,"limits":gen_step.limits,"errors":result.get("errors").unwrap_or(&json!([]))});
                for key in ["reviseNote","replanFinished","replanFailedStep","replanMode"] { payload[key] = result[key].clone(); }
                format!("## generate {key}\nThis block is the step to perform. End with `pacer run submit-graph --file <path> --id '{}' --step '{}'`.\n{}", run.id, s.key.step_id, fence(nonce, &format!("generate {key}"), &cap(&payload.to_string(), 7168)))
            }
            _ => continue,
        };
        blocks.push(block);
        let answered: Vec<_> = qs
            .iter()
            .filter(own_question)
            .filter(|q| q["status"] == "answered")
            .map(|q| json!({"id":q["id"],"question":q["text"],"answer":q["answer"]}))
            .collect();
        if !answered.is_empty() {
            blocks.push(fence(
                nonce,
                &format!("answers {key}"),
                &json!(answered).to_string(),
            ));
        }
    }
    Ok(blocks)
}

// TS stepResultsMap / speaksFor: a retried branch must not replace its join's result.
fn step_results(
    conn: &Connection,
    run: &str,
) -> Result<std::collections::HashMap<String, Option<Value>>, CoreError> {
    fn rank(row: &StepRow) -> (i64, bool, i64) {
        let group = row
            .trigger
            .as_deref()
            .and_then(|t| t.strip_prefix("retry:"))
            .and_then(|t| t.split_once(':'))
            .map(|(n, _)| n)
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse().ok())
            .unwrap_or(row.key.attempt);
        (group, row.key.branch.is_empty(), row.key.attempt)
    }
    let mut latest: std::collections::HashMap<String, StepRow> = std::collections::HashMap::new();
    for row in db::steps_of_run(conn, run)?
        .into_iter()
        .filter(|r| r.status == "done")
    {
        if latest
            .get(&row.key.step_id)
            .is_none_or(|prior| rank(&row) >= rank(prior))
        {
            latest.insert(row.key.step_id.clone(), row);
        }
    }
    Ok(latest
        .into_iter()
        .map(|(id, row)| (id, row.result))
        .collect())
}
