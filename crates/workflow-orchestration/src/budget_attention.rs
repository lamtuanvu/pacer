//! Live derived budget questions; no synthetic workflow question rows or side file.
use crate::ports::Store;
use crate::{budget, model::RunRow};

use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s.to_owned()
    }
}
fn clock(run: &RunRow, spent: &Value, kind: &str, now: f64) -> f64 {
    spent["attention_at_by_kind"][kind]
        .as_f64()
        .filter(|at| *at > 0.0)
        .or_else(|| {
            if spent["attention_at_by_kind"].is_object() {
                None
            } else {
                spent["attention_at"].as_f64().filter(|at| *at > 0.0)
            }
        })
        .unwrap_or(if run.updated_at != 0.0 {
            run.updated_at
        } else {
            now
        })
}

pub fn derive<S: Store>(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    // Avoid creating a workflow database on installs that have never used one.
    if !ctx.pacer_home.join("state/tasks.db").exists() {
        return Ok(vec![]);
    }
    let Some(store) =
        pacer_store::read_only::open_read_only(&ctx.pacer_home.join("state/tasks.db"))
            .map_err(pacer_workflow::defs::internal)?
    else {
        return Ok(vec![]);
    };
    if !store.tables.contains("workflow_runs") {
        return Ok(vec![]);
    }
    let conn = store.db;
    let live = S::live_runs(&conn)?;
    let letters = pacer_letters(&live);
    let mut items = Vec::new();
    for run in live.iter().filter(|r| r.parent_run_id.is_none()) {
        let b = budget::limits::<S>(run);
        let s = budget::spent::<S>(run);
        let blocked = run.orchestrator_state.as_deref() == Some("blocked");
        let budget_block = blocked
            && s["orchestrator_turns"].as_f64().unwrap_or(0.0)
                >= b["orchestrator_turns"].as_f64().unwrap_or(60.0)
            && (s["blocked_by"] == "budget" || run.reason.as_deref() == Some("turn budget spent"));
        if blocked && !budget_block {
            continue;
        }
        let title = crate::summary::trim(&run.title);
        let subject = if title.is_empty() {
            "A workflow run".to_owned()
        } else {
            format!(
                "Workflow \"{}\"",
                clip(title.split(['\r', '\n']).next().unwrap_or(title), 60)
            )
        };
        for (field, prefix, unit, label) in [
            (
                "orchestrator_turns",
                "budget",
                "planning steps",
                "planning budget",
            ),
            ("message_turns", "budget_msg", "messages", "message budget"),
        ] {
            if budget_block && field == "message_turns" {
                continue;
            }
            let used = s[field].as_f64().unwrap_or(0.0);
            let limit = b[field].as_f64().unwrap_or(0.0);
            let full = budget_block || (limit > 0.0 && used >= limit);
            if !full && !(limit > 0.0 && used / limit >= 0.8) {
                continue;
            }
            let kind = format!("{prefix}_{}", if full { "spent" } else { "warn" });
            let at = clock(run, &s, &kind, ctx.now);
            let mut patch = json!({"id":run.id,"expect_rev":run.rev});
            patch[field] = json!(limit + 20.0);
            let mut actions = vec![
                json!({"label":format!("Add 20 {unit}"),"op":"run.set_budget","params":patch,"style":"primary"}),
            ];
            if full {
                let collapsed = run.title.replace("\r\n", " ").replace(['\r', '\n'], " ");
                let raw = collapsed.trim_matches(['\t', '\n', '\r', ' ', '\u{00a0}']);
                let name = if raw.is_empty() { &run.workflow } else { raw };
                actions.push(json!({"label":"Stop run","op":"run.stop","params":{"id":run.id,"expect_rev":run.rev},"style":"danger","confirm":format!("Stop run \"{}\"?",clip(name,80))}));
            }
            let human = run.origin.as_deref().is_none_or(|s| s == "human");
            let mut item = json!({"id":format!("{kind}:{}",run.id),"kind":"question","severity":if full {"decide"} else {"problem"},"repo":null,
                "title":if full {format!("{subject} used its {label}")} else {format!("{subject} has used most of its {label}")},
                "detail":if full {format!("Add 20 {unit}.")} else {format!("Used {used} of {limit} {unit}.")},
                "raisedAt":at,"since":at,"notify":if full && (human || ctx.now-at >= 1800.0) {"important"} else {"all"},"actions":actions,
                "run":{"id":run.id,"letter":letters.get(&run.id),"title":if run.title.is_empty() {&run.workflow} else {&run.title},"priority":run.priority()}});
            if full
                && let Some(origin) = run.origin.as_deref().filter(|s| s.starts_with("external:"))
            {
                item["waitingOn"] = json!(origin);
            }
            items.push(item);
        }
    }
    Ok(items)
}

fn pacer_letters(runs: &[RunRow]) -> std::collections::HashMap<String, String> {
    pacer_read_model::runs::resolve_run_letters(
        &runs
            .iter()
            .map(|r| (r.id.clone(), r.created_at, r.letter.clone()))
            .collect::<Vec<_>>(),
    )
}
