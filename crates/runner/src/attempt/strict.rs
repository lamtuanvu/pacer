//! Strict delegation enforcement at the launch (`runner.ts` `:947`, `exec/direct.ts` `:591`):
//! the certificate is read again right before the agent starts, and the attempt runs with
//! `PACER_ENFORCEMENT_MODE=strict`, a guard failure marker and, for Claude, the strict
//! settings. Fails closed: any doubt (no work node, no readable evidence, no guard settings)
//! is a refusal and no agent starts.
use super::Inner;
use pacer_foundation::Ctx;
use pacer_lifecycle::AdmissionState;
use pacer_lifecycle::work_grants::append_work_event;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `STRICT_SERVICE_ENV` (`src/exec/login-env.ts`).
pub(super) const SERVICE_ENV: &str =
    "strict delegation enforcement runs with the certified service environment";

/// What a strict attempt adds to its launch.
pub(super) struct Strict {
    /// Where the guard reports that it could not tell the service about a denial.
    pub marker: PathBuf,
    /// `strict-claude-settings.json`'s content, for a Claude launch.
    pub settings: Option<String>,
}

/// Why a strict attempt cannot start.
pub(super) enum Refused {
    /// The control is not verified now: the task waits and is asked again.
    Unverified(String),
    /// The launch cannot be made safe: it fails with this text.
    Failed(String),
}

/// The guard failure marker of attempt `attempt` of `id` (`guard-failures/<id>-<attempt>`).
pub(crate) fn marker_path(home: &Path, id: &str, attempt: usize) -> PathBuf {
    home.join("guard-failures").join(format!("{id}-{attempt}"))
}

/// Whether `id` is strict work. A work node that cannot be read is an error, never "not strict".
fn is_strict(inner: &Inner, id: &str) -> Result<bool, String> {
    let mut state = AdmissionState::open(&inner.home).map_err(|e| e.0)?;
    let work = state.work(id).map_err(|e| e.0)?;
    Ok(work.is_some_and(|w| w["options"]["delegationEnforcement"] == "strict"))
}

/// The strict part of an attempt of `task` on `executor`: `None` for work that is not strict.
pub(super) fn prepare(
    inner: &Inner,
    ctx: &Ctx,
    task: &Value,
    strategy: &Value,
    executor: &str,
    agent: &str,
    attempt: usize,
) -> Result<Option<Strict>, Refused> {
    // A planner turn is not managed work in TypeScript (no work node), so nothing is enforced.
    if task["kind"] == "orchestrate" {
        return Ok(None);
    }
    let id = task["id"].as_str().unwrap_or("");
    let strict = is_strict(inner, id)
        .map_err(|e| Refused::Failed(format!("reading the work node failed: {e}")))?;
    if !strict {
        return Ok(None);
    }
    let repo = task["repo"]["path"]
        .as_str()
        .or(task["brief"]["repo"].as_str())
        .unwrap_or_default();
    let evidence = inner
        .host
        .strict_check(
            ctx,
            strategy,
            executor,
            repo,
            task["interactionMode"] == "conversation",
        )
        .map_err(Refused::Unverified)?;
    let settings = if agent == "claude-code" {
        Some(inner.host.strict_claude_settings(ctx).ok_or_else(|| {
            Refused::Failed("the strict Claude launch settings are unavailable".into())
        })?)
    } else {
        None
    };
    let marker = marker_path(&inner.home, id, attempt);
    let dir = marker.parent().unwrap_or(&inner.home);
    private_dir(dir)
        .map_err(|e| Refused::Failed(format!("the guard failure folder could not be made: {e}")))?;
    let _ = std::fs::remove_file(&marker);
    // The certificate read now is the one the attempt launches on: it goes on the decision and
    // into `enforcement.checked`, for a first launch and a recovery relaunch alike. It is the
    // last step, so a launch that fails before this leaves no `certified` event.
    let mut state = AdmissionState::open(&inner.home).map_err(|e| Refused::Unverified(e.0))?;
    record(&mut state, ctx, id, attempt as u64, executor, &evidence)
        .map_err(Refused::Unverified)?;
    Ok(Some(Strict { marker, settings }))
}

/// `updateWorkDecision` with the evidence, and the `enforcement.checked` event.
pub(super) fn record(
    state: &mut AdmissionState,
    ctx: &Ctx,
    id: &str,
    attempt: u64,
    executor: &str,
    evidence: &Value,
) -> Result<(), String> {
    let db = state.tasks.connection().map_err(|e| e.to_string())?;
    let data: String = db
        .query_row(
            "SELECT data FROM work_decisions WHERE task_id=? AND attempt=?",
            params![id, attempt as i64],
            |r| r.get(0),
        )
        .map_err(|_| "Dispatch decision is missing for this attempt".to_owned())?;
    let mut data: Value = serde_json::from_str(&data).map_err(|e| e.to_string())?;
    data["enforcement"] = evidence.clone();
    let text = data.to_string();
    if text.len() > 256 * 1024 {
        return Err("Work record exceeds 256 KiB".into());
    }
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE work_decisions SET data=? WHERE task_id=? AND attempt=?",
        params![text, id, attempt as i64],
    )
    .map_err(|e| e.to_string())?;
    append_work_event(
        &tx,
        id,
        ctx.now,
        "enforcement.checked",
        &json!({"attempt": attempt, "runner": executor, "state": "certified", "certificate": evidence}),
    )
    .map_err(|e| e.message)?;
    tx.commit().map_err(|e| e.to_string())
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// `strictClaudeLaunch`: `--settings <file>` before a `--`, else last (a native Claude argv has
/// no prompt operand, so nothing follows it).
pub(super) fn claude_argv(argv: &[String], settings: &Path) -> Vec<String> {
    let at = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let mut copy = argv.to_vec();
    copy.splice(
        at..at,
        ["--settings".to_owned(), settings.display().to_string()],
    );
    copy
}

/// Where a strict Claude launch finds its settings in the run directory.
pub(super) fn settings_path(dir: &Path) -> PathBuf {
    dir.join("strict-claude-settings.json")
}

/// Writes the settings file into the run directory (which exists), private to the service.
pub(super) fn write_settings(dir: &Path, content: &str) -> Result<(), String> {
    pacer_foundation::fsutil::write_private(&settings_path(dir), content.as_bytes())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_go_before_a_separator_and_otherwise_last() {
        let argv = ["claude", "-p", "--model", "m"].map(String::from);
        let at = claude_argv(&argv, Path::new("/run/s.json"));
        assert_eq!(at[4..], ["--settings", "/run/s.json"]);
        let argv = ["claude", "-p", "--", "go"].map(String::from);
        let at = claude_argv(&argv, Path::new("/run/s.json"));
        assert_eq!(
            at,
            ["claude", "-p", "--settings", "/run/s.json", "--", "go"]
        );
    }
}
