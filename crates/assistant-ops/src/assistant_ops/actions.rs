//! `propose_action`: a proposal becomes a card the user confirms (`buildCard` in `src/assistant/actions.ts`). It
//! never runs on its own.
//!
//! Only the operations in [`PROPOSABLE`] can be proposed, each with a strict parameter schema; `requestId` and
//! `expect_rev` are the host's, never the model's, so a proposal naming either is dropped. The title and summary
//! come from the operation and its parameters, never from the model, and a task card carries the task's revision
//! as it is when the card is made.
use super::card::{Task, changes, describe, line, read_task};
use super::redact::Redactor;
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Map, Value, json};

pub const PROPOSABLE: [&str; 10] = [
    "dispatch.retry",
    "task.retry",
    "dispatch.stop",
    "task.stop",
    "dispatch.answer",
    "task.answer",
    "delegation.pause",
    "delegation.resume",
    "dispatch.submit",
    "navigate",
];

/// Read access to the task a card concerns. Injected in tests.
pub trait CardDeps: Send + Sync {
    fn task(&self, ctx: &Ctx, id: &str) -> Result<Option<Task>, CoreError>;
    /// Whether the task is managed work (it has a work node), so its ops are `dispatch.*`.
    fn managed(&self, ctx: &Ctx, id: &str) -> bool;
}

/// The task store: the task record and its work node.
pub struct StoreCards;

impl CardDeps for StoreCards {
    fn task(&self, ctx: &Ctx, id: &str) -> Result<Option<Task>, CoreError> {
        read_task(ctx, id)
    }

    fn managed(&self, ctx: &Ctx, id: &str) -> bool {
        let Ok(mut store) = pacer_store::TaskStore::open(&ctx.pacer_home) else {
            return false;
        };
        let Ok(db) = store.connection() else {
            return false;
        };
        db.query_row(
            "SELECT 1 FROM work_nodes WHERE task_id=?1",
            [id],
            |_| Ok(()),
        )
        .is_ok()
    }
}

#[derive(Debug, PartialEq)]
pub enum CardResult {
    Card(Value),
    Note(String),
}

const MALFORMED: &str = "A proposed action was dropped: it was malformed.";

/// `z.string().min(min).max(max)` on an optional key, counting UTF-16 units; `Err` when present and invalid.
fn text(
    params: &Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> Result<Option<String>, ()> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if (min..=max).contains(&s.encode_utf16().count()) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(()),
    }
}

fn required(params: &Map<String, Value>, key: &str, min: usize, max: usize) -> Result<String, ()> {
    text(params, key, min, max)?.ok_or(())
}

/// `^([1-9]|1\d|2[0-4])h$|^([1-9]\d?|[1-9]\d{2}|1[0-3]\d{2}|1440)m$`: at most 24 hours.
fn pause_length(value: &str) -> bool {
    let digits =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && !s.starts_with('0');
    if let Some(n) = value.strip_suffix('h') {
        digits(n) && n.len() <= 2 && n.parse::<u32>().is_ok_and(|n| (1..=24).contains(&n))
    } else if let Some(n) = value.strip_suffix('m') {
        digits(n)
            && n.len() <= 4
            && n.parse::<u32>()
                .is_ok_and(|n| (1..=1399).contains(&n) || n == 1440)
    } else {
        false
    }
}

/// The strict schema of `key`: the parsed parameters in schema order, or `Err` (an unknown key included).
fn parse(key: &str, params: &Map<String, Value>) -> Result<Map<String, Value>, ()> {
    let allowed: &[&str] = match key {
        "retry" => &["id", "feedback"],
        "stop" => &["id"],
        "answer" => &["id", "text"],
        "delegation.pause" => &["for", "reason"],
        "delegation.resume" => &[],
        "dispatch.submit" => &["goal", "repo", "title"],
        "navigate" => &["to", "id"],
        _ => return Err(()),
    };
    if params.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(());
    }
    let mut out = Map::new();
    let mut put = |k: &str, v: Option<String>| {
        if let Some(v) = v {
            out.insert(k.into(), json!(v));
        }
    };
    match key {
        "retry" => {
            put("id", Some(required(params, "id", 1, 128)?));
            put("feedback", text(params, "feedback", 0, 2000)?);
        }
        "stop" => put("id", Some(required(params, "id", 1, 128)?)),
        "answer" => {
            put("id", Some(required(params, "id", 1, 128)?));
            put("text", Some(required(params, "text", 1, 2000)?));
        }
        "delegation.pause" => {
            let length = required(params, "for", 0, usize::MAX)?;
            if !pause_length(&length) {
                return Err(());
            }
            put("for", Some(length));
            put("reason", text(params, "reason", 0, 200)?);
        }
        "dispatch.submit" => {
            put("goal", Some(required(params, "goal", 1, 20_000)?));
            put("repo", Some(required(params, "repo", 1, 4096)?));
            put("title", text(params, "title", 0, 500)?);
        }
        "navigate" => {
            let to = required(params, "to", 0, usize::MAX)?;
            if !matches!(
                to.as_str(),
                "task" | "tasks" | "needs-you" | "overview" | "settings-assistant"
            ) {
                return Err(());
            }
            put("to", Some(to));
            put("id", text(params, "id", 1, 128)?);
        }
        _ => {}
    }
    Ok(out)
}

/// `proposalSchema`: `{op: string ≤ 64, params: record = {}, why: string ≤ 600 = ""}`.
pub fn parse_proposal(proposal: &Value) -> Option<(String, Map<String, Value>, String)> {
    let object = proposal.as_object()?;
    let op = object
        .get("op")?
        .as_str()
        .filter(|op| op.encode_utf16().count() <= 64)?;
    let params = match object.get("params") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return None,
    };
    let why = match object.get("why") {
        None => String::new(),
        Some(Value::String(why)) if why.encode_utf16().count() <= 600 => why.clone(),
        Some(_) => return None,
    };
    Some((op.to_owned(), params, why))
}

/// `encodeURIComponent`.
fn uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `card-` and the first eight hex digits of a random UUID.
fn card_id() -> String {
    format!("card-{:08x}", rand::random::<u32>())
}

/// `buildCard`: a card from a proposal, or the note that says why it was dropped.
#[allow(clippy::too_many_lines)]
pub fn build_card(
    ctx: &Ctx,
    proposal: &Value,
    deps: &dyn CardDeps,
    redactor: &Redactor,
) -> CardResult {
    let Some((op, params, why)) = parse_proposal(proposal) else {
        return CardResult::Note(MALFORMED.into());
    };
    if !PROPOSABLE.contains(&op.as_str()) {
        return CardResult::Note(format!(
            "A proposed action was dropped: {} is not an action the assistant can propose.",
            pacer_read_model::js::slice(&redactor.text(&op), 40)
        ));
    }
    let why = redactor.text(&why);
    let id = card_id();
    let kind = op
        .strip_prefix("dispatch.")
        .or_else(|| op.strip_prefix("task."))
        .filter(|_| op != "navigate")
        .unwrap_or(&op)
        .to_owned();
    let key = if matches!(
        op.as_str(),
        "delegation.pause" | "delegation.resume" | "dispatch.submit" | "navigate"
    ) {
        op.as_str()
    } else {
        kind.as_str()
    };
    let Ok(p) = parse(key, &params) else {
        return CardResult::Note(format!(
            "A proposed {op} action was dropped: its parameters were invalid."
        ));
    };
    let s = |k: &str| {
        p.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match op.as_str() {
        "navigate" => {
            let (to, target) = (s("to"), p.get("id").and_then(Value::as_str));
            if to == "task" && target.is_none() {
                return CardResult::Note("A proposed link was dropped: it named no task.".into());
            }
            let (href, label) = match to.as_str() {
                "task" => (
                    format!("#/tasks/{}", uri_component(target.unwrap_or_default())),
                    "Open task",
                ),
                "tasks" => ("#/tasks".to_owned(), "Open tasks"),
                "needs-you" => ("#/needs-you".to_owned(), "Open Needs you"),
                "overview" => ("#/overview".to_owned(), "Open Overview"),
                _ => ("#/settings".to_owned(), "Open assistant settings"),
            };
            return CardResult::Card(
                json!({"id": id, "op": "navigate", "params": p, "title": label, "summary": label,
                "editable": [], "why": why, "href": href, "state": "pending"}),
            );
        }
        "delegation.resume" => {
            return CardResult::Card(
                json!({"id": id, "op": op, "params": {}, "title": "Resume delegation",
                "summary": "Resume delegating new work.", "editable": [], "why": why, "state": "pending"}),
            );
        }
        "delegation.pause" => {
            let length = s("for");
            let reason = p
                .get("reason")
                .and_then(Value::as_str)
                .filter(|r| !r.is_empty())
                .map(|r| redactor.text(r));
            let mut stored = Map::new();
            stored.insert("for".into(), json!(length));
            let mut editable = Vec::new();
            if let Some(reason) = &reason {
                stored.insert("reason".into(), json!(reason));
                editable.push(json!({"name": "reason", "label": "Reason", "value": reason}));
            }
            let (n, unit) = (
                &length[..length.len() - 1],
                if length.ends_with('h') {
                    "hours"
                } else {
                    "minutes"
                },
            );
            return CardResult::Card(
                json!({"id": id, "op": op, "params": stored, "title": "Pause delegation",
                "summary": format!("Pause new delegation for {n} {unit}. Running work continues."),
                "editable": editable, "why": why, "state": "pending"}),
            );
        }
        "dispatch.submit" => {
            let goal = redactor.text(&s("goal"));
            let mut stored = Map::new();
            stored.insert("goal".into(), json!(goal));
            stored.insert("repo".into(), json!(s("repo")));
            if let Some(title) = p
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                stored.insert("title".into(), json!(redactor.text(title)));
            }
            return CardResult::Card(
                json!({"id": id, "op": op, "params": stored, "title": "New task",
                "summary": "Open the New task composer with this request filled in. Nothing is submitted until you press Delegate.",
                "editable": [{"name": "goal", "label": "Request", "value": goal}], "why": why, "state": "pending"}),
            );
        }
        _ => {}
    }
    // Task-scoped ops: the revision is read now, when the card is made, never when it is clicked.
    let task_id = s("id");
    let task = match deps.task(ctx, &task_id) {
        Ok(Some(task)) => task,
        _ => {
            return CardResult::Note(format!(
                "A proposed {kind} action was dropped: there is no task {}.",
                pacer_read_model::js::slice(&redactor.text(&task_id), 40)
            ));
        }
    };
    let managed = deps.managed(ctx, &task_id);
    let real = format!("{}.{kind}", if managed { "dispatch" } else { "task" });
    let name = line(
        redactor,
        if task.title.is_empty() {
            &task_id
        } else {
            &task.title
        },
        60,
    );
    let (subject, question, facts) = describe(
        redactor,
        &kind,
        changes(&kind).unwrap_or_default(),
        &task,
        &task_id,
    );
    let mut card = Map::new();
    card.insert("id".into(), json!(id));
    card.insert("op".into(), json!(real));
    let mut stored = Map::new();
    stored.insert("id".into(), json!(task_id));
    stored.insert("expect_rev".into(), task.rev.clone());
    let (title, summary, editable) = match kind.as_str() {
        "retry" => {
            // Only managed work takes feedback; a plain task retry would silently drop it.
            let feedback = p
                .get("feedback")
                .and_then(Value::as_str)
                .filter(|f| managed && !f.is_empty())
                .map(|f| redactor.text(f));
            if let Some(feedback) = &feedback {
                stored.insert("feedback".into(), json!(feedback));
            }
            let editable = if managed {
                json!([{"name": "feedback", "label": "Feedback for the new attempt", "value": feedback.unwrap_or_default()}])
            } else {
                json!([])
            };
            (
                "Retry task",
                format!(
                    "Retry “{name}” as a new attempt in the same worktree when it still exists, on the executor pacer routes it to."
                ),
                editable,
            )
        }
        "stop" => (
            "Stop task",
            format!("Stop “{name}” and the work under it."),
            json!([]),
        ),
        _ => {
            let answer = redactor.text(&s("text"));
            stored.insert("text".into(), json!(answer));
            (
                "Answer the executor",
                format!(
                    "Send this answer to the executor working on “{name}”. You can edit it first."
                ),
                json!([{"name": "text", "label": "Answer", "value": answer}]),
            )
        }
    };
    card.insert("params".into(), Value::Object(stored));
    card.insert("title".into(), json!(title));
    card.insert("summary".into(), json!(summary));
    card.insert("subject".into(), json!(subject));
    card.insert("question".into(), json!(question));
    card.insert("facts".into(), json!(facts));
    card.insert("editable".into(), editable);
    card.insert("why".into(), json!(why));
    card.insert("state".into(), json!("pending"));
    CardResult::Card(Value::Object(card))
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
