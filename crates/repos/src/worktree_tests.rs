#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Git-fixture tests: temp repositories with a local bare origin. Nothing here touches a real
//! remote or the developer's repositories.
use super::*;
use std::{fs, os::unix::fs::symlink, process::Command};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str) -> String {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    git(dir, &["add", "-A"]);
    git(
        dir,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", text],
    );
    git(dir, &["rev-parse", "HEAD"])
}

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    repo: PathBuf,
    origin: PathBuf,
}

impl Fixture {
    /// A repository on `main` with one commit, cloned from a bare origin whose HEAD is `main`.
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let base = root.path().canonicalize().unwrap();
        let origin = base.join("origin.git");
        fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let repo = base.join("work repo \u{1f600}");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, "README.md", "one");
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        let home = base.join("pacer-home");
        Self {
            _root: root,
            home,
            repo,
            origin,
        }
    }
    fn top(&self) -> &str {
        self.repo.to_str().unwrap()
    }
    fn info(&self) -> RepoInfo {
        RepoInfo {
            top: self.top().to_owned(),
            sub: String::new(),
        }
    }
}

#[test]
fn the_path_is_name_dash_sha1_of_the_real_path_with_every_utf16_unit_sanitised() {
    let f = Fixture::new();
    let path = task_worktree_path(&f.home, f.top(), "task1");
    let tag = path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    // Space is one `_`; the emoji is two UTF-16 units and so two `_`.
    assert!(tag.starts_with("work_repo___-"), "{tag}");
    assert_eq!(tag.len(), "work_repo___-".len() + 8);
    assert!(tag[tag.len() - 8..].bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        path.parent().unwrap().parent().unwrap(),
        f.home.join("worktrees")
    );
    assert_eq!(path.file_name().unwrap(), "task1");
    // A symlinked spelling of the same checkout lands in the same place.
    let alias = f.home.join("alias");
    fs::create_dir_all(&f.home).unwrap();
    symlink(&f.repo, &alias).unwrap();
    assert_eq!(
        task_worktree_path(&f.home, alias.to_str().unwrap(), "task1"),
        path
    );
    // A path that does not exist is hashed as written.
    let missing = task_worktree_path(&f.home, "/no/such/dir/x", "t");
    assert!(
        missing
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("x-")
    );
}

#[test]
fn create_makes_the_branch_at_the_base_and_remove_keeps_it() {
    let f = Fixture::new();
    let sha = git(&f.repo, &["rev-parse", "HEAD"]);
    let w = create_task_worktree(&f.home, &f.info(), "t1", &sha).unwrap();
    assert_eq!(w.branch, "pacer/t1");
    assert_eq!(w.base, sha);
    assert_eq!(w.workdir, w.path);
    assert_eq!(git(&w.path, &["rev-parse", "HEAD"]), sha);
    assert_eq!(
        git(&w.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "pacer/t1"
    );
    assert_eq!(worktree_dirty(w.path.to_str().unwrap()), Some(false));
    assert_eq!(
        worktree_unchanged(w.path.to_str().unwrap(), Some(&sha)),
        Some(true)
    );
    assert_eq!(worktree_unchanged(w.path.to_str().unwrap(), None), None);
    fs::write(w.path.join("new.txt"), "x").unwrap();
    assert_eq!(worktree_dirty(w.path.to_str().unwrap()), Some(true));
    assert_eq!(
        worktree_unchanged(w.path.to_str().unwrap(), Some(&sha)),
        Some(false)
    );
    // A clean tree with a commit beyond base is not unchanged.
    git(&w.path, &["add", "-A"]);
    git(
        &w.path,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "two"],
    );
    assert_eq!(
        worktree_unchanged(w.path.to_str().unwrap(), Some(&sha)),
        Some(false)
    );
    // Removal refuses a dirty tree without force, keeps the branch either way.
    fs::write(w.path.join("dirty.txt"), "x").unwrap();
    let refused = remove_task_worktree(f.top(), w.path.to_str().unwrap(), false).unwrap_err();
    assert!(
        refused.starts_with("git worktree remove failed: "),
        "{refused}"
    );
    assert!(w.path.exists());
    remove_task_worktree(f.top(), w.path.to_str().unwrap(), true).unwrap();
    assert!(!w.path.exists());
    assert_eq!(
        git(&f.repo, &["rev-parse", "--verify", "refs/heads/pacer/t1"]).len(),
        40
    );
    assert_eq!(worktree_dirty(w.path.to_str().unwrap()), None);
}

#[test]
fn create_in_a_subdirectory_reports_the_workdir_and_an_existing_branch_is_the_first_stderr_line() {
    let f = Fixture::new();
    commit(&f.repo, "pkg/lib.txt", "lib");
    let sha = git(&f.repo, &["rev-parse", "HEAD"]);
    let info = RepoInfo {
        top: f.top().to_owned(),
        sub: "pkg".to_owned(),
    };
    let w = create_task_worktree(&f.home, &info, "t2", &sha).unwrap();
    assert_eq!(w.workdir, w.path.join("pkg"));
    let again = create_task_worktree(&f.home, &info, "t2", &sha).unwrap_err();
    assert!(
        again.starts_with("git worktree add failed: fatal: "),
        "{again}"
    );
    assert!(!again.contains('\n'));
    let bad = create_task_worktree(&f.home, &info, "t3", "no-such-ref").unwrap_err();
    assert!(
        bad.starts_with("git worktree add failed: fatal: invalid reference"),
        "{bad}"
    );
}

fn resolve(
    f: &Fixture,
    brief: BaseBrief,
    configured: Option<&str>,
    local_head: bool,
) -> Result<ResolvedBase, String> {
    resolve_worktree_base(f.top(), &brief, configured, local_head)
}

#[test]
fn base_order_is_brief_then_head_then_configured_then_origin_default() {
    let f = Fixture::new();
    let first = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["branch", "side"]);
    let second = commit(&f.repo, "two.txt", "two");
    // Brief base wins over everything.
    let b = BaseBrief {
        base: Some("side".into()),
        worktree_base: Some(WorktreeBase::Head),
    };
    assert_eq!(
        resolve(&f, b, Some("main"), false).unwrap(),
        ResolvedBase {
            base: "side".into(),
            sha: first.clone()
        }
    );
    // `worktree_base=head`, then the configured branch.
    let head = BaseBrief {
        base: None,
        worktree_base: Some(WorktreeBase::Head),
    };
    assert_eq!(
        resolve(&f, head, Some("side"), false).unwrap(),
        ResolvedBase {
            base: "HEAD".into(),
            sha: second.clone()
        }
    );
    let configured = BaseBrief {
        base: None,
        worktree_base: Some(WorktreeBase::Default),
    };
    assert_eq!(
        resolve(&f, configured, Some("side"), false).unwrap().base,
        "side"
    );
    // Nothing else: fetch, then origin's default branch. Origin still has only the first commit.
    let r = resolve(&f, BaseBrief::default(), None, false).unwrap();
    assert_eq!(
        r,
        ResolvedBase {
            base: "origin/main".into(),
            sha: first.clone()
        }
    );
    // An empty brief base or configured branch counts as none.
    let empty = BaseBrief {
        base: Some(String::new()),
        worktree_base: None,
    };
    assert_eq!(
        resolve(&f, empty, Some(""), false).unwrap().base,
        "origin/main"
    );
    // The SHA is the pin: a later origin commit does not move the answer already returned.
    git(&f.repo, &["push", "-q", "origin", "main"]);
    assert_eq!(
        resolve(&f, BaseBrief::default(), None, false).unwrap().sha,
        second
    );
    assert_ne!(r.sha, second);
}

#[test]
fn a_fetch_failure_is_an_error_and_never_falls_back_to_a_local_branch() {
    let f = Fixture::new();
    fs::remove_dir_all(&f.origin).unwrap();
    let e = resolve(&f, BaseBrief::default(), None, false).unwrap_err();
    assert!(
        e.starts_with("cannot fetch origin for worktree base: ")
            && e.ends_with("; use --worktree-base head to opt in to the current HEAD"),
        "{e}"
    );
    // Also with allow_local_head, because origin exists: only a repository with no origin falls to HEAD.
    assert!(resolve(&f, BaseBrief::default(), None, true).is_err());
    // An explicit `default` request in a repository with no origin still needs origin.
    git(&f.repo, &["remote", "remove", "origin"]);
    let default = BaseBrief {
        base: None,
        worktree_base: Some(WorktreeBase::Default),
    };
    assert!(
        resolve(&f, default, None, true)
            .unwrap_err()
            .starts_with("cannot fetch origin")
    );
    // Automatic child placement works in a local-only repository.
    let r = resolve(&f, BaseBrief::default(), None, true).unwrap();
    assert_eq!(r.base, "HEAD");
    assert_eq!(r.sha, git(&f.repo, &["rev-parse", "HEAD"]));
}

#[test]
fn an_origin_with_no_resolvable_default_and_an_unknown_base_are_errors() {
    let f = Fixture::new();
    let e = resolve(
        &f,
        BaseBrief {
            base: Some("nope".into()),
            worktree_base: None,
        },
        None,
        false,
    )
    .unwrap_err();
    assert!(
        e.starts_with("cannot resolve worktree base nope: fatal: "),
        "{e}"
    );
    // Origin HEAD points at a branch that does not exist: ls-remote gives no `ref:` line.
    git(&f.origin, &["symbolic-ref", "HEAD", "refs/heads/gone"]);
    let e = resolve(&f, BaseBrief::default(), None, false).unwrap_err();
    assert_eq!(
        e,
        "cannot determine origin's default branch; use --worktree-base head or an explicit base"
    );
}

#[test]
fn restore_recreates_the_checkout_from_the_retained_branch() {
    let f = Fixture::new();
    let sha = git(&f.repo, &["rev-parse", "HEAD"]);
    let w = create_task_worktree(&f.home, &f.info(), "t4", &sha).unwrap();
    // Still present: nothing is added.
    let workdir = w.workdir.to_str().unwrap();
    assert_eq!(
        restore_task_worktree(&f.home, f.top(), workdir, "t4").unwrap(),
        Restored::Ready(w.workdir.clone())
    );
    remove_task_worktree(f.top(), w.path.to_str().unwrap(), false).unwrap();
    assert_eq!(
        restore_task_worktree(&f.home, f.top(), workdir, "t4").unwrap(),
        Restored::Ready(w.workdir.clone())
    );
    assert_eq!(
        git(&w.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "pacer/t4"
    );
    // A subdirectory workdir restores the checkout root and returns the subdirectory.
    remove_task_worktree(f.top(), w.path.to_str().unwrap(), false).unwrap();
    let sub = format!("{workdir}/pkg");
    assert_eq!(
        restore_task_worktree(&f.home, f.top(), &sub, "t4").unwrap(),
        Restored::Ready(PathBuf::from(&sub))
    );
    assert!(w.path.join(".git").exists());
}

#[test]
fn restore_never_creates_a_replacement_branch() {
    let f = Fixture::new();
    let dir = task_worktrees_dir(&f.home)
        .join("tag-00000000")
        .join("ghost");
    let r = restore_task_worktree(&f.home, f.top(), dir.to_str().unwrap(), "ghost").unwrap();
    assert_eq!(r, Restored::MissingBranch);
    assert!(!dir.exists());
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["rev-parse", "--verify", "-q", "refs/heads/pacer/ghost"])
            .status()
            .unwrap()
            .code()
            != Some(0)
    );
}

#[test]
fn restore_refuses_paths_that_escape_or_are_not_the_owners() {
    let f = Fixture::new();
    let sha = git(&f.repo, &["rev-parse", "HEAD"]);
    let w = create_task_worktree(&f.home, &f.info(), "t5", &sha).unwrap();
    remove_task_worktree(f.top(), w.path.to_str().unwrap(), false).unwrap();
    let unavailable = "Task worktree is unavailable; restore it before retrying";
    let dir = task_worktrees_dir(&f.home);
    let tag = w
        .path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let d = dir.to_str().unwrap();
    let cases = [
        format!("{d}-evil/{tag}/t5"),  // outside the worktrees directory
        format!("{d}/{tag}/other"),    // another owner
        format!("{d}/{tag}/t5/../t5"), // dot-dot segment
        format!("{d}/{tag}/./t5"),     // dot segment
        format!("{d}//{tag}/t5"),      // empty segment
        format!("{d}/{tag}/t5/"),      // trailing empty segment
        format!("{d}/{tag}"),          // no owner segment
        "/etc".to_owned(),
        String::new(),
    ];
    for case in &cases {
        assert_eq!(
            restore_task_worktree(&f.home, f.top(), case, "t5").unwrap_err(),
            unavailable,
            "{case}"
        );
    }
    assert!(!w.path.exists(), "nothing was restored by a refused path");
    // Parity: TypeScript checks the path text only, so a symlink standing in for the tag
    // directory is followed (the checkout lands in the link's target).
    let outside = f.home.join("outside");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, dir.join("linked-tag")).unwrap();
    let via = format!("{d}/linked-tag/t5");
    assert_eq!(
        restore_task_worktree(&f.home, f.top(), &via, "t5").unwrap(),
        Restored::Ready(PathBuf::from(&via))
    );
    assert!(outside.join("t5").join(".git").exists());
}

fn task<'a>() -> PlacementTask<'a> {
    PlacementTask {
        research: false,
        requested: Requested::Auto,
        reason: None,
        goal: None,
        context: None,
        scope: None,
    }
}

#[test]
fn placement_order_is_explicit_busy_research_dirty_wording_then_strategy() {
    let mut t = task();
    t.requested = Requested::Current;
    t.reason = Some("  needs the build cache \n");
    let p = resolve_placement(&t, WorktreeMode::NewChild, true, false);
    assert_eq!(
        (p.mode, p.why.as_str()),
        (Mode::Current, "agent: needs the build cache")
    );
    t.requested = Requested::New;
    t.reason = Some("   ");
    assert_eq!(
        resolve_placement(&t, WorktreeMode::Current, false, false).why,
        "agent: no reason given"
    );
    t.reason = None;
    assert_eq!(
        resolve_placement(&t, WorktreeMode::Current, false, false).mode,
        Mode::New
    );

    let mut t = task();
    t.research = true;
    // Busy beats research.
    let p = resolve_placement(&t, WorktreeMode::Current, true, false);
    assert_eq!(
        (p.mode, p.why.as_str()),
        (Mode::New, "another task is writing there")
    );
    let p = resolve_placement(&t, WorktreeMode::NewChild, false, false);
    assert_eq!((p.mode, p.why.as_str()), (Mode::Current, "read-only kind"));

    let mut t = task();
    t.scope = Some("Continue the IN-PROGRESS refactor");
    let p = resolve_placement(&t, WorktreeMode::NewChild, false, true);
    assert_eq!(
        (p.mode, p.why.as_str()),
        (Mode::Current, "builds on uncommitted work")
    );
    // The wording alone, or a dirty tree alone, is not enough.
    assert_eq!(
        resolve_placement(&t, WorktreeMode::NewChild, false, false).why,
        "strategy default"
    );
    t.scope = None;
    assert_eq!(
        resolve_placement(&t, WorktreeMode::NewChild, false, true).why,
        "strategy default"
    );
    for wording in [
        "uncommitted",
        "in progress",
        "in-progress",
        "Working tree",
        "working-tree",
        "unstaged",
    ] {
        t.goal = Some(wording);
        assert_eq!(
            resolve_placement(&t, WorktreeMode::NewChild, false, true).why,
            "builds on uncommitted work",
            "{wording}"
        );
    }
    for other in [
        "inprogress",
        "in  progress",
        "working trees x",
        "commit",
        "\u{130}n progress",
    ] {
        t.goal = Some(other);
        let expect = if other == "working trees x" {
            "builds on uncommitted work"
        } else {
            "strategy default"
        };
        assert_eq!(
            resolve_placement(&t, WorktreeMode::NewChild, false, true).why,
            expect,
            "{other}"
        );
    }
    t.goal = None;
    assert_eq!(
        resolve_placement(&t, WorktreeMode::Current, false, false).mode,
        Mode::Current
    );
    assert_eq!(
        resolve_placement(&t, WorktreeMode::ChildOfCurrent, false, false).mode,
        Mode::New
    );
}

#[test]
fn reuse_placement_is_current_only_for_the_brief_repo_itself() {
    let f = Fixture::new();
    let alias = f.home.join("alias");
    fs::create_dir_all(&f.home).unwrap();
    symlink(&f.repo, &alias).unwrap();
    let p = reuse_worktree_placement(alias.to_str().unwrap(), f.top());
    assert_eq!(
        (p.mode, p.why.as_str()),
        (Mode::Current, "reuse task worktree")
    );
    assert_eq!(
        reuse_worktree_placement("/elsewhere", f.top()).mode,
        Mode::New
    );
}

#[test]
fn refusals_use_the_runner_texts() {
    let current = |why: &str| Placement {
        mode: Mode::Current,
        why: why.to_owned(),
    };
    let new = Placement {
        mode: Mode::New,
        why: "strategy default".to_owned(),
    };
    let busy = "another pacer task is running in the current worktree; in-place execution refused";
    let dirty = "current worktree has uncommitted changes";
    assert_eq!(
        placement_refusal(&current("strategy default"), false, true, false),
        Some(busy)
    );
    assert_eq!(
        placement_refusal(&current("strategy default"), false, false, true),
        Some(dirty)
    );
    // A dirty tree only refuses the strategy default; an explicit or reuse placement goes on.
    assert_eq!(
        placement_refusal(&current("agent: x"), false, false, true),
        None
    );
    assert_eq!(
        placement_refusal(&current("builds on uncommitted work"), false, false, true),
        None
    );
    // A reused worktree that is busy is refused whatever the mode.
    assert_eq!(placement_refusal(&new, true, true, false), Some(busy));
    assert_eq!(placement_refusal(&new, false, true, true), None);
    assert_eq!(placement_refusal(&new, true, false, true), None);
}
