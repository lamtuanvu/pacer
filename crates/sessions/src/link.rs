//! Session state on task events. Durable evidence survives service restarts.
use crate::{dirs::session_directory, run::read_run};
use pacer_foundation::Ctx;
use serde_json::{Value, json};

pub fn task_session(ctx: &Ctx, id: &str) -> Option<Value> {
    let dir = session_directory(ctx, id).ok()??;
    if !dir.join("session.log").exists() && !dir.join("session.ckpt").exists() {
        return None;
    }
    let run = read_run(&dir);
    let state: Value = std::fs::read(dir.join("session.state"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let live = run.alive && run.exit.is_none();
    Some(json!({"host":"builtin","live":live,"controller":null,
        "active":if live {state["active"].clone()} else {Value::Null},
        "viewers":if live {state["viewers"].as_u64().unwrap_or(0).min(16)} else {0}}))
}
