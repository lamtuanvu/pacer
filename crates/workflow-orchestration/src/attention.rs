//! Run attention derived from the durable workflow store, composed by the server read model.
use crate::{budget, model::RunRow, ports::Store};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use serde_json::{Value, json};

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.into()
    }
}
fn collapsed(s: &str) -> String {
    s.replace("\r\n", " ").replace(['\r', '\n'], " ")
}
fn trimmed(s: &str) -> String {
    crate::summary::trim(&collapsed(s)).into()
}
fn subject(run: &RunRow) -> String {
    let title = trimmed(&run.title);
    clip(
        if title.is_empty() {
            &run.workflow
        } else {
            &title
        },
        80,
    )
}

fn run_ref(run: &RunRow, letter: Option<&String>) -> Value {
    json!({"id":run.id,"letter":letter,"title":if run.title.is_empty(){&run.workflow}else{&run.title},"priority":run.priority()})
}
fn notify(run: &RunRow, now: f64, at: f64, quiet: bool) -> &'static str {
    if !quiet && (run.origin.as_deref().is_none_or(|s| s == "human") || now - at >= 1800.0) {
        "important"
    } else {
        "all"
    }
}
fn external(item: &mut Value, run: &RunRow) {
    if let Some(origin) = run.origin.as_deref().filter(|s| s.starts_with("external:")) {
        item["waitingOn"] = json!(origin);
    }
}
fn stop(run: &RunRow) -> Value {
    json!({"label":"Stop run","op":"run.stop","params":{"id":run.id,"expect_rev":run.rev},"style":"danger","confirm":format!("Stop run \"{}\"?",subject(run))})
}

pub fn derive<S: Store>(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    let mut items = crate::budget_attention::derive::<S>(ctx)?;
    let Some(read) = pacer_store::read_only::open_read_only(&ctx.pacer_home.join("state/tasks.db"))
        .map_err(internal)?
    else {
        return Ok(items);
    };
    if !read.tables.contains("workflow_runs") || !read.tables.contains("workflow_questions") {
        return Ok(items);
    }
    let runs = S::live_runs(&read.db)?;
    let letters = pacer_read_model::runs::resolve_run_letters(
        &runs
            .iter()
            .map(|r| (r.id.clone(), r.created_at, r.letter.clone()))
            .collect::<Vec<_>>(),
    );
    for run in runs
        .iter()
        .filter(|r| r.parent_run_id.is_none() && r.orchestrator_state.as_deref() == Some("blocked"))
    {
        let spent = budget::spent::<S>(run);
        let limits = budget::limits::<S>(run);
        let budget_block = spent["orchestrator_turns"].as_f64().unwrap_or(0.0)
            >= limits["orchestrator_turns"].as_f64().unwrap_or(60.0)
            && (spent["blocked_by"] == "budget"
                || run.reason.as_deref() == Some("turn budget spent"));
        if budget_block {
            continue;
        }
        let unresolved = spent["blocked_by"] == "unresolved"
            || run
                .reason
                .as_deref()
                .is_some_and(|s| s.contains("unresolved"));
        let kind = if unresolved {
            "unresolved_wake"
        } else {
            "orchestrator_failed"
        };
        let at = spent["attention_at_by_kind"][kind]
            .as_f64()
            .filter(|n| *n > 0.0)
            .or_else(|| {
                (!spent["attention_at_by_kind"].is_object())
                    .then(|| spent["attention_at"].as_f64())
                    .flatten()
                    .filter(|n| *n > 0.0)
            })
            .unwrap_or(if run.updated_at != 0.0 {
                run.updated_at
            } else {
                ctx.now
            });
        let raw = pacer_foundation::js_semantics::js_trim(&run.title);
        let subject = if raw.is_empty() {
            "A workflow run".into()
        } else {
            format!(
                "Workflow \"{}\"",
                clip(raw.split(['\r', '\n']).next().unwrap_or(raw), 60)
            )
        };
        let mut actions = vec![
            json!({"label":"Retry now","op":"run.retry_orchestrator","params":{"id":run.id,"expect_rev":run.rev}}),
        ];
        let current = run.planner.as_deref().unwrap_or("claude-code");
        if let Some((target, name)) = [
            ("claude-code", "Claude Code"),
            ("codex", "Codex"),
            ("cursor", "Cursor"),
            ("opencode", "OpenCode"),
        ]
        .into_iter()
        .find(|(id, _)| *id != current)
        {
            actions.push(json!({"label":format!("Switch to {name}"),"op":"run.set_planner","params":{"id":run.id,"expect_rev":run.rev,"planner":target}}));
        }
        actions.push(stop(run));
        let mut item = json!({"id":format!("{kind}:{}",run.id),"kind":"orchestrator_failed","severity":"blocked","repo":null,"title":if unresolved {format!("{subject} is waiting for a restart")}else{format!("{subject} stopped")},"detail":if unresolved {"Nothing it did resolved what it was waiting for. Retry now."}else{"The planner failed several times in a row. Retry now."},"raisedAt":at,"since":at,"notify":notify(run,ctx.now,at,false),"actions":actions,"run":run_ref(run,letters.get(&run.id))});
        external(&mut item, run);
        items.push(item);
    }
    sync_failure_episodes(ctx, &items)?;
    pacer_read_model::attention::sort(&mut items);
    Ok(items)
}

// The common snapshot hook applies dismiss/snooze. Keep failure episode
// identities current before it takes the same attention lock.
fn sync_failure_episodes(ctx: &Ctx, items: &[Value]) -> Result<(), CoreError> {
    use pacer_foundation::{
        fsutil::{read_json, write_private},
        lock::{LockOptions, with_lock},
    };
    with_lock(ctx, "attention", LockOptions::default(), || {
        let path = ctx.pacer_home.join("state/attention.json");
        let mut store = read_json::<serde_json::Map<String, Value>>(&path).unwrap_or_default();
        let before = store.clone();
        let failure =
            |id: &str| id.starts_with("orchestrator_failed:") || id.starts_with("unresolved_wake:");
        store.retain(|id, _| !failure(id) || items.iter().any(|i| i["id"] == id.as_str()));
        for item in items
            .iter()
            .filter(|i| i["id"].as_str().is_some_and(failure))
        {
            let id = item["id"].as_str().unwrap_or_default();
            if store.get(id).is_none_or(|v| v["since"] != item["since"]) {
                store.insert(id.into(), json!({"since":item["since"]}));
            }
        }
        if store != before {
            write_private(
                &path,
                serde_json::to_string(&store).map_err(internal)?.as_bytes(),
            )
            .map_err(internal)?;
        }
        Ok(())
    })
    .map_err(internal)?
}
