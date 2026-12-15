//! `pacer clean [--dry-run] [--force] [--json]`: remove the worktrees of settled, reviewed,
//! dismissed or resolved tasks (their branches stay). The `task.clean` operation does the sweep,
//! so the service that runs the tasks is the one that cleans them; the text is the TypeScript
//! layout built from its `removed` and `kept` lists, and a dry run adds the bytes the worktrees
//! hold (FIX19).
use crate::common::{service_hint, stringify, text};
use crate::lifecycle::gate;
use crate::{error::CliError, invocation::Invocation, table::Flag};
use serde_json::{Map, Value, json};

pub const FLAGS: &[Flag] = &[
    Flag::boolean("dry-run", "report what would be removed and remove nothing"),
    Flag::boolean(
        "force",
        "also remove worktrees with uncommitted changes or open messages",
    ),
    Flag::boolean("json", "print the JSON the operation returned"),
];

/// The lines of a clean result: one per task, `nothing to clean` when there are none. A dry run
/// ends with the total size of the worktrees it would remove.
pub(crate) fn render(result: &Value, dry_run: bool) -> String {
    let mut lines: Vec<String> = result["removed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| {
            format!(
                "{} {}",
                text(id),
                if dry_run {
                    "would be removed"
                } else {
                    "removed"
                }
            )
        })
        .collect();
    lines.extend(
        result["kept"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|k| format!("{} kept: {}", text(&k["id"]), text(&k["reason"]))),
    );
    if lines.is_empty() {
        return "nothing to clean".into();
    }
    let sizes: Vec<u64> = result["worktree_bytes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w["bytes"].as_u64())
        .collect();
    if dry_run && !sizes.is_empty() {
        lines.push(format!(
            "would free {} bytes in {} worktree{}",
            sizes.iter().sum::<u64>(),
            sizes.len(),
            if sizes.len() == 1 { "" } else { "s" }
        ));
    }
    lines.join("\n")
}

pub fn clean(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let dry_run = inv.args.has("dry-run");
    let mut params = Map::new();
    params.insert("dry_run".into(), json!(dry_run));
    params.insert("force".into(), json!(inv.args.has("force")));
    gate(inv, "task.clean", &params)?;
    let result = inv
        .call("task.clean", Value::Object(params))
        .map_err(service_hint)?;
    if inv.args.has("json") {
        inv.io.line(&stringify(&result, None));
    } else {
        inv.io.line(&render(&result, dry_run));
    }
    Ok(0)
}

#[cfg(test)]
#[path = "clean_tests.rs"]
mod tests;
