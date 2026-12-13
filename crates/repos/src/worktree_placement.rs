//! Placement (R35), from `resolvePlacement` and `reuseWorktreePlacement` in
//! `src/tasks/types.ts`, and the refusal texts of `src/exec/direct.ts`. Pure: the caller
//! supplies whether the workspace is busy and whether the checkout is dirty.
use super::worktree::real_path;
use pacer_js_json::js_semantics::trim;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Current,
    New,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::New => "new",
        }
    }
}

/// `WorktreeRequest`: what the delegating caller asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requested {
    Current,
    New,
    Auto,
}

/// The strategy's `execution.worktree`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeMode {
    ChildOfCurrent,
    NewChild,
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub mode: Mode,
    pub why: String,
}

/// The task fields `resolvePlacement` reads.
#[derive(Debug, Clone, Copy)]
pub struct PlacementTask<'a> {
    pub research: bool,
    pub requested: Requested,
    pub reason: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub context: Option<&'a str>,
    pub scope: Option<&'a str>,
}

/// `/uncommitted|in[ -]progress|working[ -]tree|unstaged/i` (ASCII case folding only, as a
/// non-Unicode JavaScript regex).
fn mentions_uncommitted(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["uncommitted", "unstaged"]
        .iter()
        .any(|w| lower.contains(w))
        || ["in", "working"]
            .iter()
            .zip(["progress", "tree"])
            .any(|(a, b)| {
                [' ', '-']
                    .iter()
                    .any(|sep| lower.contains(&format!("{a}{sep}{b}")))
            })
}

/// Explicit, then busy → `new`, then research → `current`, then dirty plus uncommitted
/// wording → `current`, then the strategy default.
pub fn resolve_placement(
    task: &PlacementTask<'_>,
    strategy: WorktreeMode,
    busy: bool,
    dirty: bool,
) -> Placement {
    let explicit = match task.requested {
        Requested::Current => Some(Mode::Current),
        Requested::New => Some(Mode::New),
        Requested::Auto => None,
    };
    if let Some(mode) = explicit {
        let reason = trim(task.reason.unwrap_or(""));
        let reason = if reason.is_empty() {
            "no reason given"
        } else {
            reason
        };
        return Placement {
            mode,
            why: format!("agent: {reason}"),
        };
    }
    let placed = |mode, why: &str| Placement {
        mode,
        why: why.to_owned(),
    };
    if busy {
        return placed(Mode::New, "another task is writing there");
    }
    if task.research {
        return placed(Mode::Current, "read-only kind");
    }
    let text = [task.goal, task.context, task.scope]
        .map(|s| s.unwrap_or(""))
        .join("\n");
    if dirty && mentions_uncommitted(&text) {
        return placed(Mode::Current, "builds on uncommitted work");
    }
    placed(
        if strategy == WorktreeMode::Current {
            Mode::Current
        } else {
            Mode::New
        },
        "strategy default",
    )
}

/// A retried attempt reusing a prior checkout: in place when that path is the brief repo
/// itself, else isolated.
pub fn reuse_worktree_placement(worktree: &str, brief_repo: &str) -> Placement {
    let same = real_path(worktree) == real_path(brief_repo);
    Placement {
        mode: if same { Mode::Current } else { Mode::New },
        why: "reuse task worktree".to_owned(),
    }
}

/// The refusal for a resolved placement, or `None` to go ahead. `reused` is whether the task
/// already has a worktree (`task.worktree`).
pub fn placement_refusal(
    placement: &Placement,
    reused: bool,
    busy: bool,
    dirty: bool,
) -> Option<&'static str> {
    let current = placement.mode == Mode::Current;
    if (reused && busy) || (current && (busy || (placement.why == "strategy default" && dirty))) {
        return Some(if busy {
            "another pacer task is running in the current worktree; in-place execution refused"
        } else {
            "current worktree has uncommitted changes"
        });
    }
    None
}
