//! `assistant.card.refresh`: rebuild a card whose task changed, with the task's current revision, and redraw
//! the rows and question it shows from the task as it is now (`refreshCard` and `describe` in `actions.ts`).
use super::redact::Redactor;
use super::strategy::{self, agent_name, entries};
use super::{not_found, with_db};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_read_model::{js::stringify, tasks::task_data};
use pacer_store::{TaskStore, assistant};
use serde_json::{Value, json};

/// What each task op does, in words that are true of that op whatever its arguments.
fn changes(kind: &str) -> Option<&'static str> {
    match kind {
        "retry" => Some("Starts a new attempt in the same worktree when it still exists."),
        "stop" => Some("Stops the task and the work under it."),
        "answer" => Some("Sends the answer below to the executor working on the task."),
        _ => None,
    }
}

/// `taskStatus({state}).label`.
fn status_label(state: &str) -> &'static str {
    match state {
        "needs_input" => "Needs your answer",
        "running" => "Working",
        "queued" => "Queued",
        "done" => "Completed",
        "partial" => "Incomplete",
        "failed" => "Failed",
        "limit" => "Out of quota",
        "stopped" => "Stopped",
        _ => "Unknown",
    }
}

/// `executorLabel(id)` with no account list: an agent's name, its account, and the host it runs on.
fn executor_label(id: &str) -> String {
    if id.is_empty() {
        return "Automatic".to_owned();
    }
    let mut at = id.split('@');
    let local = at.next().unwrap_or("");
    let host = at.next().filter(|h| !h.is_empty());
    let mut parts = local.split('#');
    let agent = parts.next().unwrap_or("");
    let name = parts.next();
    let known = |id: &str| agent_name(id).to_owned();
    let label = if agent == "opencode" {
        name.map_or_else(|| "OpenCode".to_owned(), known)
    } else {
        let suffix = name
            .filter(|n| !n.is_empty())
            .map_or_else(String::new, |n| format!(" · {n}"));
        format!("{}{suffix}", known(agent))
    };
    host.map_or_else(|| label.clone(), |h| format!("{label} on {h}"))
}

/// Redacted first, then cut: a secret is never clipped into something the redactor no longer recognises. One line.
fn line(redactor: &Redactor, text: &str, max: usize) -> String {
    let clean = redactor.text(text);
    let one = clean
        .split(|c: char| {
            c.is_whitespace() || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if one.chars().count() > max {
        format!("{}…", one.chars().take(max - 1).collect::<String>())
    } else {
        one
    }
}

/// The task a card concerns, as the card's rows draw it.
struct Task {
    rev: Value,
    title: String,
    state: String,
    executor: Option<String>,
}

fn read_task(ctx: &Ctx, id: &str) -> Result<Option<Task>, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(super::store_error)?;
    let Some(record) = store.read(id).map_err(super::store_error)? else {
        return Ok(None);
    };
    let executor = [&record["run"]["executor"], &record["executor"]]
        .into_iter()
        .find(|v| !v.is_null())
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);
    Ok(Some(Task {
        rev: record["rev"].clone(),
        title: task_data(&record, &|_| false)["title"]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        state: record["state"].as_str().unwrap_or("").to_owned(),
        executor,
    }))
}

/// Every configured endpoint key pacer can read without a prompt, plus the service token, for redaction only.
/// A key kept in the Keychain is not read here: pattern redaction still covers key-shaped strings.
fn configured_secrets(ctx: &Ctx, strategy: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (name, account) in entries(strategy.get("accounts")) {
        let source = account["connection"]["key"].as_str().unwrap_or("none");
        let valid = !name.is_empty()
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if account.get("kind").and_then(Value::as_str) != Some("endpoint")
            || !account
                .get("connection")
                .is_some_and(pacer_read_model::js::truth)
            || !valid
        {
            continue;
        }
        let key = if let Some(var) = source.strip_prefix("env:") {
            ctx.env.get(var).cloned()
        } else if source == "file" {
            std::fs::read_to_string(ctx.pacer_home.join("secrets").join(format!("{name}.key"))).ok()
        } else {
            None
        };
        out.extend(key.filter(|k| !k.is_empty()));
    }
    if let Ok(token) = std::fs::read_to_string(ctx.pacer_home.join("token")) {
        let token = token.trim().to_owned();
        if !token.is_empty() {
            out.push(token);
        }
    }
    out
}

pub(super) fn refresh(ctx: &Ctx, turn_id: &str, card_id: &str) -> Result<Value, CoreError> {
    let turn = with_db(ctx, |db| assistant::turn(db, turn_id))?;
    let card = turn
        .as_ref()
        .and_then(|t| t["cards"].as_array())
        .and_then(|cards| cards.iter().find(|c| c["id"].as_str() == Some(card_id)))
        .cloned()
        .ok_or_else(|| not_found("Unknown action card."))?;
    let id = card["params"]["id"].as_str().map(str::to_owned);
    let task = match &id {
        Some(id) => read_task(ctx, id)?,
        None => None,
    };
    let (Some(id), Some(task)) = (id, task) else {
        return Err(not_found("That task no longer exists."));
    };
    let op = card["op"].as_str().unwrap_or("");
    let kind = op
        .strip_prefix("dispatch.")
        .or_else(|| op.strip_prefix("task."))
        .unwrap_or(op);
    let drawn = match changes(kind) {
        Some(change) => {
            let strategy = strategy::load(ctx)?;
            let redactor = Redactor::new(
                configured_secrets(ctx, &strategy),
                ctx.home.to_string_lossy().into_owned(),
            );
            let subject = line(
                &redactor,
                if task.title.is_empty() {
                    &id
                } else {
                    &task.title
                },
                60,
            );
            let active = matches!(task.state.as_str(), "running" | "needs_input");
            let agent = (kind != "retry" && active)
                .then_some(task.executor.as_deref())
                .flatten()
                .map(|e| line(&redactor, &executor_label(e), 40));
            let question = match kind {
                "retry" => format!("Retry {subject}?"),
                "stop" => format!(
                    "Stop {subject}{}?",
                    agent
                        .as_ref()
                        .map_or_else(String::new, |a| format!(" on {a}"))
                ),
                _ => format!(
                    "Answer {} on {subject}?",
                    agent.as_deref().unwrap_or("the executor")
                ),
            };
            let mut facts = vec![
                json!({"label":"Task","value":format!("{subject} · {}", status_label(&task.state))}),
            ];
            if let Some(agent) = &agent {
                facts.push(json!({"label":"Runs on","value":agent}));
            }
            facts.push(json!({"label":"Changes","value":change}));
            Some((subject, question, facts))
        }
        None => None,
    };
    let rev = task.rev;
    let update = with_db(ctx, |db| {
        assistant::update_card(
            db,
            turn_id,
            card_id,
            |card| {
                card.insert("state".into(), json!("pending"));
                card.shift_remove("result");
                card.shift_remove("decidedAt");
                match &drawn {
                    Some((subject, question, facts)) => {
                        card.insert("subject".into(), json!(subject));
                        card.insert("question".into(), json!(question));
                        card.insert("facts".into(), json!(facts));
                    }
                    None => {
                        card.shift_remove("facts");
                        card.shift_remove("question");
                    }
                }
                if let Some(params) = card.get_mut("params").and_then(Value::as_object_mut) {
                    params.insert("expect_rev".into(), rev.clone());
                }
            },
            stringify,
        )
    })?;
    super::card_result(update)
}
