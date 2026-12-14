//! Worktree base resolution (R36), from `resolveWorktreeBase` in `src/supervisor/worktree.ts`:
//! `brief.base`, then HEAD (`worktree_base=head`), then the configured base branch, then the
//! origin default after a fetch. A failed fetch is an error and never falls back. The result
//! is pinned to a commit SHA.
use super::{run::run, worktree::first_line};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeBase {
    Default,
    Head,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaseBrief {
    pub base: Option<String>,
    pub worktree_base: Option<WorktreeBase>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBase {
    pub base: String,
    pub sha: String,
}

/// `refs/heads/<branch>` out of `git ls-remote --symref origin HEAD`, as
/// `/^ref: refs\/heads\/(.+)\tHEAD$/m`.
fn default_branch(listing: &str) -> Option<&str> {
    listing.split('\n').find_map(|line| {
        let branch = line
            .strip_prefix("ref: refs/heads/")?
            .strip_suffix("\tHEAD")?;
        let ok = !branch.is_empty() && !branch.contains(['\r', '\u{2028}', '\u{2029}']);
        ok.then_some(branch)
    })
}

fn is_sha(text: &str) -> bool {
    (40..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Resolve once to an immutable commit; never silently use a stale local branch.
/// `allow_local_head` lets an automatic child placement work in a repository with no `origin`.
pub fn resolve_worktree_base(
    top: &str,
    brief: &BaseBrief,
    configured: Option<&str>,
    allow_local_head: bool,
) -> Result<ResolvedBase, String> {
    let mut base: Option<String> = match &brief.base {
        Some(base) => Some(base.clone()),
        None if brief.worktree_base == Some(WorktreeBase::Head) => Some("HEAD".to_owned()),
        None => configured.map(str::to_owned),
    };
    base.take_if(|b| b.is_empty());
    if base.is_none() && allow_local_head && brief.worktree_base.is_none() {
        let remotes = run(&["git", "-C", top, "remote"], None, Duration::from_secs(10));
        if remotes.code == 0 && !remotes.stdout.split_whitespace().any(|r| r == "origin") {
            base = Some("HEAD".to_owned());
        }
    }
    let base = match base {
        Some(base) => base,
        None => {
            let fetched = run(
                &[
                    "git",
                    "-C",
                    top,
                    "fetch",
                    "--prune",
                    "origin",
                    "+refs/heads/*:refs/remotes/origin/*",
                ],
                None,
                Duration::from_secs(60),
            );
            if fetched.code != 0 {
                return Err(format!(
                    "cannot fetch origin for worktree base: {}; use --worktree-base head to opt in to the current HEAD",
                    first_line(&fetched.stderr)
                ));
            }
            let remote = run(
                &["git", "-C", top, "ls-remote", "--symref", "origin", "HEAD"],
                None,
                Duration::from_secs(30),
            );
            let branch = if remote.code == 0 {
                default_branch(&remote.stdout)
            } else {
                None
            };
            let Some(branch) = branch else {
                return Err("cannot determine origin's default branch; use --worktree-base head or an explicit base".to_owned());
            };
            format!("origin/{branch}")
        }
    };
    let spec = format!("{base}^{{commit}}");
    let commit = run(
        &["git", "-C", top, "rev-parse", "--verify", &spec],
        None,
        Duration::from_secs(10),
    );
    let sha = pacer_js_json::js_semantics::trim(&commit.stdout).to_owned();
    if commit.code != 0 || !is_sha(&sha) {
        return Err(format!(
            "cannot resolve worktree base {base}: {}",
            first_line(&commit.stderr)
        ));
    }
    Ok(ResolvedBase { base, sha })
}
