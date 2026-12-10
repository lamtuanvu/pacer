//! Running work, as far as an install command needs to know before it changes the command link
//! or removes the data home: delegated tasks that are running or queued, read from the task
//! store without opening it for writing.
use crate::roots::InstallRoots;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockingTask {
    pub id: String,
    pub state: String,
    pub goal: String,
}

/// Tasks that block a handback or an uninstall. A seam so scenarios can name their own.
pub trait WorkProbe {
    fn active_tasks(&self) -> Result<Vec<BlockingTask>, String>;
}

/// Reads `<pacer home>/state/tasks.db`; a missing store means no work.
pub struct TaskStoreProbe<'a> {
    pub roots: &'a InstallRoots,
    /// Include queued tasks (uninstall) or only running ones (handback).
    pub include_queued: bool,
}

fn goal(record: &Value) -> String {
    let text = record["brief"]["goal"].as_str().unwrap_or("");
    let squeezed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = squeezed.chars().collect();
    if chars.len() > 60 {
        format!("{}…", chars[..59].iter().collect::<String>())
    } else {
        squeezed
    }
}

impl WorkProbe for TaskStoreProbe<'_> {
    fn active_tasks(&self) -> Result<Vec<BlockingTask>, String> {
        let path = self.roots.pacer_home.join("state/tasks.db");
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("cannot read the task store: {e}"))?;
        let states: &[&str] = if self.include_queued {
            &["running", "queued", "needs_input"]
        } else {
            &["running", "needs_input"]
        };
        let mut statement = db
            .prepare("SELECT id, state, record FROM tasks WHERE state = ?1 ORDER BY id")
            .map_err(|e| format!("cannot read the task store: {e}"))?;
        let mut found = Vec::new();
        for state in states {
            let rows = statement
                .query_map([state], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| format!("cannot read the task store: {e}"))?;
            for row in rows {
                let (id, state, record) =
                    row.map_err(|e| format!("cannot read the task store: {e}"))?;
                let record: Value = serde_json::from_str(&record).unwrap_or(Value::Null);
                // A workflow root is a synthetic task, not running work.
                if record["kind"] == "workflow-root" {
                    continue;
                }
                found.push(BlockingTask {
                    id,
                    state,
                    goal: goal(&record),
                });
            }
        }
        Ok(found)
    }
}
