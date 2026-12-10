//! Which tasks may be cleaned (R55): terminal, settled by a verdict, and no later retry waiting.
use crate::root::{Verified, verified_task_worktree_root};
use pacer_foundation::Ctx;
use pacer_store::TaskStore;
use serde_json::Value;
use std::{collections::HashSet, path::Path};

pub const TERMINAL: [&str; 6] = [
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// JavaScript truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

pub fn state(t: &Value) -> &str {
    t.get("state").and_then(Value::as_str).unwrap_or("")
}

pub fn id(t: &Value) -> &str {
    t.get("id").and_then(Value::as_str).unwrap_or("")
}

/// `cleanable` from `src/tasks/cleanup.ts`.
pub fn cleanable(t: &Value) -> bool {
    let question = t.get("question").filter(|q| !q.is_null());
    let answered = question.is_some_and(|q| q.get("answer").is_some());
    TERMINAL.contains(&state(t))
        && (state(t) != "needs_input" || answered)
        && !(question.is_some() && !answered)
        && (truthy(t.get("review")) || truthy(t.get("dismissed")) || truthy(t.get("resolved")))
}

/// Whether a workflow review waits on this task. The workflow tables belong to a later slice;
/// until it lands, any task a step or conflict names is held unless it has a verdict or a
/// retry (conservative: a held task keeps its worktree).
pub fn review_holds(ctx: &Ctx, t: &Value) -> bool {
    if truthy(t.get("review")) || truthy(t.get("retriedBy")) {
        return false;
    }
    let ids = [id(t).to_owned()];
    pacer_store::read_only::workflow_involved(&ctx.pacer_home, Some(&ids)).unwrap_or(true)
}

/// Every successor is read under the owner's clean lock. Retry takes this lock before linking one.
pub fn cleanable_chain(ctx: &Ctx, store: &mut TaskStore, task: &Value) -> bool {
    let mut seen = HashSet::new();
    let mut current = task.clone();
    loop {
        if !seen.insert(id(&current).to_owned())
            || !cleanable(&current)
            || review_holds(ctx, &current)
        {
            return false;
        }
        let Some(next) = current
            .get("retriedBy")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return true;
        };
        match store.read(next) {
            Ok(Some(t)) => current = t,
            _ => return false,
        }
    }
}

/// A retry defers only to a verified ancestor owner; unrelated paths keep the ownership warning.
pub fn ancestor_owns_worktree(
    store: &mut TaskStore,
    worktrees: &Path,
    task: &Value,
    wt: &str,
) -> bool {
    let mut seen = HashSet::from([id(task).to_owned()]);
    let mut next = task
        .get("retryOf")
        .and_then(Value::as_str)
        .map(str::to_owned);
    while let Some(ancestor_id) = next.filter(|i| !i.is_empty() && !seen.contains(i)) {
        seen.insert(ancestor_id.clone());
        let Ok(Some(ancestor)) = store.read(&ancestor_id) else {
            return false;
        };
        if matches!(
            verified_task_worktree_root(worktrees, &ancestor_id, wt),
            Ok(Verified::Own(_))
        ) {
            return true;
        }
        next = ancestor
            .get("retryOf")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    false
}

/// The cached real path (`cachedPath`): never touches a filesystem that may be hung.
fn real(path: &str) -> String {
    pacer_repos::cached_path(path).real
}

/// Another task that is not cleanable still uses this path or one inside or around it.
pub fn shared_with_other(store: &mut TaskStore, t: &Value, path: &Path) -> bool {
    let me = real(&path.to_string_lossy());
    let Ok(all) = store.list(&pacer_store::TaskFilter::default()) else {
        return true;
    };
    all.iter().any(|other| {
        id(other) != id(t)
            && !cleanable(other)
            && [
                other.get("worktree"),
                other.pointer("/result/worktree"),
                other.pointer("/run/workdir"),
                other.pointer("/brief/repo"),
            ]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|p| !p.is_empty())
            .any(|p| {
                let a = real(p);
                a == me || a.starts_with(&format!("{me}/")) || me.starts_with(&format!("{a}/"))
            })
    })
}
