//! Executor identity for paid-account authorization, matching `isExecutorSession`.
use pacer_foundation::Ctx;
use regex::Regex;
use std::{path::Path, sync::LazyLock};

/// Resolve the caller before any account migration or write. A work grant is an
/// executor identity; orchestrator turns remain separate, as in TypeScript.
pub fn executor_session_by_role(ctx: &Ctx, cwd: &Path) -> bool {
    let present = |key| ctx.env.get(key).is_some_and(|v| !v.is_empty());
    if ctx.env.get("PACER_ROLE").map(String::as_str) == Some("orchestrator") {
        return false;
    }
    if ctx.env.get("PACER_ROLE").map(String::as_str) == Some("executor")
        || present("PACER_WORK_GRANT")
    {
        return true;
    }
    static TASK: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^t-[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$").ok());
    let cwd = crate::js::resolve(cwd);
    let own = |home: &Path| {
        cwd.strip_prefix(home.join("worktrees"))
            .ok()
            .and_then(|p| p.components().nth(1))
            .is_some_and(|id| {
                TASK.as_ref()
                    .is_some_and(|r| r.is_match(&id.as_os_str().to_string_lossy()))
            })
    };
    if own(&ctx.pacer_home) || ctx.pacer_home.canonicalize().is_ok_and(|home| own(&home)) {
        return true;
    }
    static ORCA: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"/orca/workspaces/[^/]+/pacer-(t-[0-9]{8}-[0-9]{6}-[0-9a-f]{4})-([^/]+)(?:/|$)")
            .ok()
    });
    let path = cwd.to_string_lossy();
    let Some(captures) = ORCA.as_ref().and_then(|r| r.captures(&path)) else {
        return false;
    };
    let Some(name) = captures.get(2) else {
        return false;
    };
    pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| s["providers"].as_object().cloned())
        .is_some_and(|providers| providers.keys().any(|id| orca_name(id) == name.as_str()))
}

fn orca_name(id: &str) -> String {
    // `orcaWorktreeName`, including Unicode letters and numbers.
    static STEPS: LazyLock<Option<[Regex; 4]>> = LazyLock::new(|| {
        Some([
            Regex::new(r"[^\p{L}\p{N}._-]+").ok()?,
            Regex::new(r"-+").ok()?,
            Regex::new(r"\.{2,}").ok()?,
            Regex::new(r"^[.-]+|[.-]+$").ok()?,
        ])
    });
    let Some([other, dashes, dots, edges]) = STEPS.as_ref() else {
        return id.into();
    };
    let id = other.replace_all(id, "-");
    let id = dashes.replace_all(&id, "-");
    let id = dots.replace_all(&id, ".");
    edges.replace_all(&id, "").into_owned()
}
