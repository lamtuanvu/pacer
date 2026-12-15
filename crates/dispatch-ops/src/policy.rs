//! Project policy for routing and dispatch previews (`src/core/project-policy.ts`): the
//! repository a `repo` input names and the identity a strict policy requires.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::AdmissionError;
use serde_json::{Value, json};
use std::path::Path;

fn invalid(message: &str) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

pub fn policy_error(AdmissionError(message): AdmissionError) -> CoreError {
    let hint = if message.starts_with("Cannot read") {
        "Check project-strategies.json permissions before delegating."
    } else {
        "Repair project-strategies.json before delegating; no global fallback was used."
    };
    invalid(&message).hint(hint)
}

/// A project naming its executors makes repository identity mandatory.
fn policy_is_strict(projects: &Value) -> bool {
    projects["projects"]
        .as_object()
        .is_some_and(|projects| projects.values().any(|p| !p["executors"].is_null()))
}

/// `requirePolicyIdentity`.
pub fn require_policy_identity(repo: &Value, projects: &Value) -> Result<(), CoreError> {
    if repo["identityUnverified"] == true && policy_is_strict(projects) {
        return Err(invalid("Cannot establish repository identity for project routing").hint(
            "Restore Git access and retry; project policy cannot safely fall back to global routing.",
        ));
    }
    Ok(())
}

fn registered(ctx: &Ctx, value: &str, read_only: bool) -> Result<Value, CoreError> {
    pacer_repos::list_repos(ctx, read_only)
        .map_err(internal)?
        .into_iter()
        .find(|known| known.key == value)
        .map(|known| known.to_json())
        .ok_or_else(|| invalid("repo must be an absolute path or a registered repo key"))
}

/// `resolvePolicyRepoInput`: an absolute checkout registers (strictly when the policy names
/// executors); any other value names a registered repository. Unlike TypeScript, registration
/// takes the `repos` lock, so a lock timeout answers `internal`.
pub fn policy_repo(ctx: &Ctx, value: &str, projects: &Value) -> Result<Value, CoreError> {
    policy_repo_with(ctx, value, projects, LockOptions::default())
}

/// `requireRepoDirectory` (`src/core/repos.ts`): the refusals a missing or non-directory path gets
/// before anything registers it.
fn require_repo_directory(path: &str) -> Result<(), CoreError> {
    // TypeScript names the canonical path: the deepest existing ancestor resolved, the rest kept.
    let shown = || {
        // `path.resolve`: `.` and `..` segments are folded lexically before the path is shown.
        let mut folded = std::path::PathBuf::new();
        for part in Path::new(path).components() {
            match part {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    folded.pop();
                }
                other => folded.push(other.as_os_str()),
            }
        }
        let mut rest = Vec::new();
        let mut at = folded.as_path();
        loop {
            if let Ok(real) = std::fs::canonicalize(at) {
                let mut out = real;
                out.extend(rest.iter().rev());
                return out.display().to_string();
            }
            match (at.parent(), at.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_owned());
                    at = parent;
                }
                _ => return folded.display().to_string(),
            }
        }
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(CoreError::new(
            Code::InvalidInput,
            format!("repo is not a directory: {}", shown()),
        )),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Err(CoreError::new(
                Code::InvalidInput,
                format!("repo does not exist: {}", shown()),
            ))
        }
        // Any other failure is left to the registration, as before.
        Err(_) => Ok(()),
    }
}

/// [`policy_repo`] with the `repos` lock bound the caller can afford (the drain waits 250 ms).
pub fn policy_repo_with(
    ctx: &Ctx,
    value: &str,
    projects: &Value,
    lock: LockOptions,
) -> Result<Value, CoreError> {
    if !Path::new(value).is_absolute() {
        return registered(ctx, value, false);
    }
    require_repo_directory(value)?;
    let strict = policy_is_strict(projects);
    let mut repo = with_lock(ctx, "repos", lock, || {
        pacer_repos::register_repo(ctx, value, strict)
    })
    .map_err(internal)??;
    repo["path"] = json!(pacer_repos::canonical(value).map_err(internal)?);
    require_policy_identity(&repo, projects)?;
    Ok(repo)
}

/// `resolvePolicyRepoInputReadOnly`: the same repository, recording nothing.
pub fn policy_repo_read_only(ctx: &Ctx, value: &str, projects: &Value) -> Result<Value, CoreError> {
    let repo = if Path::new(value).is_absolute() {
        let strict = policy_is_strict(projects);
        let mut repo = pacer_repos::resolve_repo_read_only(ctx, value, strict)?;
        repo["path"] = json!(pacer_repos::canonical(value).map_err(internal)?);
        repo
    } else {
        registered(ctx, value, true)?
    };
    require_policy_identity(&repo, projects)?;
    Ok(repo)
}
