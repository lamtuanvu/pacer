//! Stop-hook backpressure. A repeated pending set eventually releases the planner and escalates.
use super::{Result, number, store, text};
use crate::{msg_ops::is_closed, policy};
use pacer_foundation::Ctx;
use pacer_store::{TaskStore, messages};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn stop(ctx: &Ctx, me: &str) -> Result<String> {
    let config = policy::effective(&mut policy::Store::new(&ctx.pacer_home), None)?;
    if config["config"]["hooks"]["stop"] != "block" {
        return Ok(String::new());
    }
    let mut db = TaskStore::open(&ctx.pacer_home)?;
    messages::ensure_schema(&mut db)?;
    let generic = me.split(':').take(2).collect::<Vec<_>>().join(":");
    let mut pending = std::collections::BTreeMap::new();
    for to in [me, generic.as_str()] {
        // Hooks inspect the entire set, even when rendering is bounded.
        let ids:Vec<String>=db.connection()?.prepare("SELECT id FROM messages q WHERE recipient=? AND (status IN ('pending','delivered') OR (kind='question' AND status='read' AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.reply_to=q.id AND a.kind='answer'))) ORDER BY id")?.query_map([to],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in ids {
            let Some(m) = messages::get(&mut db, &id)? else {
                continue;
            };
            if text(&m, "status") == "read"
                && let Some(task) = messages::task_of(text(&m, "from"))
                    .map(|id| db.read(id))
                    .transpose()?
                    .flatten()
            {
                if is_closed(&task) {
                    continue;
                }
                if text(&m, "requestId").starts_with("ask:")
                    && (task["question"]["answer"] != Value::Null
                        || task["retriedBy"] != Value::Null
                        || task["question"]["text"] != m["body"]
                        || task["question"]["at"] != m["createdAt"])
                {
                    continue;
                }
            }
            pending.insert(id, m);
        }
    }
    if pending.is_empty() {
        store::clear_hook_blocks(&mut db, me)?;
        return Ok(String::new());
    }
    let set = Sha256::digest(
        pending
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .as_bytes(),
    )
    .iter()
    .map(|b| format!("{b:02x}"))
    .collect::<String>();
    let block = store::hook_block(
        &mut db,
        me,
        &set,
        ctx.now,
        number(&config["config"]["hooks"], "stop_release_after", 2.0) as i64,
    )?;
    if !block {
        return Ok(String::new());
    }
    let mut lines = Vec::new();
    let mut bytes = 0;
    for m in pending.values().take(20) {
        let excerpt: String = text(m, "body").chars().take(400).collect();
        let line = format!(
            "- {} ({}, {}): {excerpt}",
            text(m, "from"),
            text(m, "kind"),
            text(m, "id")
        );
        if bytes + line.len() > 8192 {
            break;
        }
        bytes += line.len() + 1;
        lines.push(line);
    }
    if lines.len() < pending.len() {
        lines.push(format!(
            "- … {} more (pacer msg inbox)",
            pending.len() - lines.len()
        ));
    }
    let task = pending
        .values()
        .find_map(|m| m["taskId"].as_str())
        .unwrap_or("<task>");
    Ok(json!({"decision":"block","reason":format!("pacer: you have {} message(s) waiting before you stop:\n{}\nReply with `pacer msg send {task} \"…\"` (or `--answer <id>`); mark read with `pacer msg read <ids>`.",pending.len(),lines.join("\n"))}).to_string())
}
