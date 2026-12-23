#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::fs;

const A: &str = "cnv_aaaaaaaaaa";
const B: &str = "cnv_bbbbbbbbbb";

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join(".pacer")).unwrap();
    let ctx = Ctx::with(home.clone(), home.join(".pacer"), Default::default(), 0.0);
    World {
        _tmp: tmp,
        root,
        ctx,
    }
}

impl World {
    /// A repository with a design folder and a source, linked or not.
    fn project(&self, id: &str, at: &str, source: Option<&str>) -> Project {
        let repo = self.root.join(at);
        fs::create_dir_all(repo.join("design")).unwrap();
        fs::create_dir_all(repo.join("tokens/deep")).unwrap();
        fs::write(repo.join("tokens/brand.json"), "{}").unwrap();
        fs::write(repo.join("top.json"), "{}").unwrap();
        fs::write(repo.join("design/source"), source.unwrap_or("")).unwrap();
        let path = |p: PathBuf| p.to_str().unwrap().to_owned();
        Project {
            id: id.into(),
            root: path(repo.join("design")),
            repo: Some(path(repo)),
            opened_at: 1.0,
            views: vec![],
        }
    }
    fn grant(
        &self,
        projects: &[Project],
        caller: &PluginCaller,
        named: Option<Value>,
        from: Option<Value>,
    ) -> Result<Vec<String>, String> {
        let call = CanvasCall {
            caller,
            project: named.as_ref(),
            from: from.as_ref(),
            boards: None,
        };
        let mut notes = Vec::new();
        let trees =
            tree_grants(&self.ctx, projects, &source, &call, &mut notes).map_err(|e| e.message)?;
        let shown = trees.iter().map(|t| {
            let path = t.path.strip_prefix(&self.root).unwrap().display();
            let mode = if t.mode == TreeMode::Read { "r" } else { "rw" };
            format!("{} {mode} {path}", t.name)
        });
        Ok(shown.chain(notes).collect())
    }
}

/// The projects of these tests keep their source in a plain file.
fn source(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join("source")).ok()?;
    (!text.is_empty()).then_some(text)
}

fn executor(worktree: Option<&Path>) -> PluginCaller {
    PluginCaller::Executor {
        task_id: "t-1".into(),
        workdir: "/w".into(),
        worktree: worktree.map(|w| w.to_str().unwrap().to_owned()),
        repo: None,
        remote: false,
    }
}

#[test]
fn a_person_and_a_planner_reach_registered_projects_and_their_linked_sources() {
    let w = world();
    let mut a = w.project(A, "a", Some("tokens"));
    let b = w.project(B, "b", None);
    a.opened_at = 2.0;
    let all = [b, a];
    for caller in [PluginCaller::User, PluginCaller::Planner] {
        assert_eq!(
            w.grant(&all, &caller, None, None).unwrap(),
            [
                "project-cnv-aaaaaaaaaa rw a/design",
                "source-cnv-aaaaaaaaaa r a/tokens",
                "project-cnv-bbbbbbbbbb rw b/design"
            ]
        );
        assert_eq!(
            w.grant(&all, &caller, Some(json!(B)), None).unwrap(),
            ["project-cnv-bbbbbbbbbb rw b/design"]
        );
        for unknown in [json!("cnv_cccccccccc"), json!(7), json!(null), json!("")] {
            let error = w.grant(&all, &caller, Some(unknown), None).unwrap_err();
            assert_eq!(error, "that project is not registered");
        }
    }
}

/// An executor's canvas grant is never wider than its own worktree.
#[test]
fn an_executor_reaches_only_what_is_inside_its_own_worktree() {
    let w = world();
    let mut a = w.project(A, "a", Some("tokens"));
    let copy = w.project(A, "wt/t-1", Some("tokens"));
    let other = w.project(A, "wt/t-2", None);
    let outside = w.project(B, "b", None);
    let own = executor(Some(&w.root.join("wt/t-1")));
    let view = |task: &str, root: &str, ok| View {
        view: format!("task:{task}"),
        root: root.into(),
        task_id: Some(task.into()),
        ok,
    };
    let refused = "that project is not inside this task's worktree";
    let named = |projects: &[Project], caller: &PluginCaller, id| {
        w.grant(projects, caller, Some(json!(id)), None)
    };
    // The project of another place, and none of its task's copies.
    assert_eq!(named(&[a.clone()], &own, A).unwrap_err(), refused);
    a.views = vec![view("t-2", &other.root, true)];
    assert_eq!(named(&[a.clone()], &own, A).unwrap_err(), refused);
    // A view that says it is this task's but lies elsewhere.
    a.views = vec![view("t-1", &other.root, true)];
    assert_eq!(named(&[a.clone()], &own, A).unwrap_err(), refused);
    a.views = vec![view("t-1", &copy.root, false)];
    assert_eq!(named(&[a.clone()], &own, A).unwrap_err(), refused);
    // Its own copy, with the source of its own worktree.
    a.views = vec![
        view("t-2", &other.root, true),
        view("t-1", &copy.root, true),
    ];
    let reached = [
        "project-cnv-aaaaaaaaaa rw wt/t-1/design",
        "source-cnv-aaaaaaaaaa r wt/t-1/tokens",
    ];
    assert_eq!(named(&[a.clone()], &own, A).unwrap(), reached);
    // Without a name the others are not there, and nothing is said about them.
    let all = [a.clone(), outside.clone()];
    assert_eq!(w.grant(&all, &own, None, None).unwrap(), reached);
    assert_eq!(named(&all, &own, B).unwrap_err(), refused);
    // A project that lives in the worktree itself.
    let born = Project {
        id: B.into(),
        ..copy.clone()
    };
    assert_eq!(named(&[born], &own, B).unwrap().len(), 2);
    // A task pacer made no worktree for reaches none.
    let none = executor(None);
    assert_eq!(w.grant(&all, &none, None, None).unwrap(), [""; 0]);
    assert_eq!(named(&all, &none, A).unwrap_err(), refused);
    // `from` is below its own worktree too.
    let from = |from: &str| w.grant(&all, &own, Some(json!(A)), Some(json!(from)));
    assert_eq!(
        from("tokens/deep").unwrap()[1],
        "source-cnv-aaaaaaaaaa r wt/t-1/tokens/deep"
    );
    assert!(from("../../a/tokens").is_err());
}

#[test]
fn a_source_the_caller_names_is_below_the_repository_or_the_call_is_refused() {
    let w = world();
    let a = [w.project(A, "a", Some("tokens"))];
    w.project(B, "b", None);
    std::os::unix::fs::symlink(w.root.join("b/tokens"), w.root.join("a/out")).unwrap();
    std::os::unix::fs::symlink(w.root.join("a/tokens"), w.root.join("a/in")).unwrap();
    let from = |from: Value| w.grant(&a, &PluginCaller::User, Some(json!(A)), Some(from));
    let tree = |path: &str| format!("source-cnv-aaaaaaaaaa r a/{path}");
    assert_eq!(from(json!("tokens/deep")).unwrap()[1], tree("tokens/deep"));
    assert_eq!(
        from(json!("./tokens//brand.json")).unwrap()[1],
        tree("tokens")
    );
    for (bad, why) in [
        (json!("/etc"), "not an absolute path"),
        (json!(w.root.join("a/tokens")), "not an absolute path"),
        (json!("C:\\x"), "not an absolute path"),
        (json!("../b/tokens"), "is not a folder of its repository"),
        (json!("tokens/../../b"), "is not a folder of its repository"),
        (json!("nowhere"), "is not a folder of its repository"),
        (json!("."), "is not a folder of its repository"),
        (json!(5), "is not a folder of its repository"),
        (json!("out"), "is not a folder of its repository"),
        (json!("top.json"), "the repository root is not a source"),
        (json!(".git"), "is not a folder of its repository"),
    ] {
        let error = from(bad.clone()).unwrap_err();
        assert!(error.contains(why), "{bad}: {error}");
    }
    // A link inside the repository is refused by the grant itself, never dropped.
    assert!(from(json!("in")).is_err());
    let alone = w.grant(&a, &PluginCaller::User, None, Some(json!("tokens")));
    assert_eq!(
        alone.unwrap_err(),
        "a source to read needs the project it belongs to"
    );
}

/// The index is the agent's text: a source that leaves the repository is no source.
#[test]
fn a_linked_source_outside_the_repository_is_not_granted() {
    let w = world();
    w.project(B, "b", None);
    let absolute = w.root.join("a/tokens");
    for (source, granted) in [
        ("../b/tokens", false),
        ("/etc", false),
        (".", false),
        ("tokens/../..", false),
        ("tokens/../tokens/deep/..", true),
        (absolute.to_str().unwrap(), true),
    ] {
        let a = [w.project(A, "a", Some(source))];
        let trees = w
            .grant(&a, &PluginCaller::User, Some(json!(A)), None)
            .unwrap();
        assert_eq!(trees.len(), 1 + usize::from(granted), "{source}: {trees:?}");
        let linked = linked_source(&a[0].root, a[0].repo.as_deref(), &super::tests::source);
        assert_eq!(linked, granted.then(|| absolute.clone()), "{source}");
    }
    // One that is missing is left out and said; the project stays.
    let a = [w.project(A, "a", Some("nowhere"))];
    let trees = w
        .grant(&a, &PluginCaller::User, Some(json!(A)), None)
        .unwrap();
    assert!(trees[1].starts_with("source of project cnv_aaaaaaaaaa was left out of the call: "));
}

#[test]
fn the_most_recent_projects_that_fit_are_granted_and_a_bad_one_is_left_out() {
    let w = world();
    let id = |i: usize| format!("cnv_{}", char::from(b'a' + i as u8).to_string().repeat(10));
    let mut all: Vec<Project> = (0..CALL_PROJECTS_MAX + 3)
        .map(|i| {
            let mut p = w.project(&id(i), &format!("r{i}"), None);
            p.opened_at = i as f64;
            p
        })
        .collect();
    let newest = all.len() - 1;
    // The newest is pacer's own data, which is never granted; the next is gone.
    all[newest].root = w.ctx.pacer_home.to_str().unwrap().into();
    all[newest - 1].root = w.root.join("gone").to_str().unwrap().into();
    let trees = w.grant(&all, &PluginCaller::Planner, None, None).unwrap();
    assert_eq!(trees.len(), CALL_PROJECTS_MAX + 1, "{trees:?}");
    assert!(trees[0].starts_with(&project_tree(&id(newest - 2))));
    assert!(
        trees[CALL_PROJECTS_MAX].starts_with("project cnv_"),
        "{trees:?}"
    );
    for i in [newest, newest - 1] {
        assert!(
            w.grant(&all, &PluginCaller::User, Some(json!(id(i))), None)
                .is_err()
        );
    }
}

/// The service's reports and approvals are private copies, read only, gone with the call.
#[test]
fn a_named_project_gets_read_only_copies_that_end_with_the_call() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    let mut a = w.project(A, "a", None);
    let copy = w.project(A, "wt/t-1", None);
    a.views = vec![View {
        view: "task:t-1".into(),
        root: copy.root.clone(),
        task_id: Some("t-1".into()),
        ok: true,
    }];
    let report = w.ctx.pacer_home.join("r.json");
    fs::write(&report, "{\"r\":1}").unwrap();
    let files = HostFiles {
        reports: vec![w.ctx.pacer_home.join("pruned.json"), report],
        approvals: [("home".to_string(), "ab".to_string())].into(),
    };
    for (caller, view, root) in [
        (PluginCaller::User, "base", &a.root),
        (
            executor(Some(&w.root.join("wt/t-1"))),
            "task:t-1",
            &copy.root,
        ),
    ] {
        let named = json!(A);
        let call = CanvasCall {
            caller: &caller,
            project: Some(&named),
            from: None,
            boards: None,
        };
        let trees = tree_grants(&w.ctx, &[a.clone()], &source, &call, &mut vec![]).unwrap();
        let grant = host_grant(&w.ctx, &a, trees, &files).unwrap();
        let names: Vec<_> = grant.trees.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["project-cnv-aaaaaaaaaa", "reports", "approvals", "built"]
        );
        assert!(grant.trees[1..].iter().all(|t| t.mode == TreeMode::Read));
        let scope = grant.scope.as_ref().unwrap();
        assert_eq!(
            (scope.view.as_str(), scope.root.as_path()),
            (view, Path::new(root))
        );
        let folder = grant.trees[1].path.parent().unwrap().to_owned();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        let files: Vec<_> = fs::read_dir(&grant.trees[1].path)
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(mode(&files[0].path()), 0o600);
        assert_eq!(fs::read_to_string(files[0].path()).unwrap(), "{\"r\":1}");
        assert_eq!(
            fs::read_to_string(folder.join("approvals/approvals.json")).unwrap(),
            "{\"v\":1,\"project\":\"cnv_aaaaaaaaaa\",\"approvals\":{\"home\":\"ab\"}}\n"
        );
        drop(grant);
        assert!(!folder.exists());
    }
}

/// A folder left by a process that was killed goes; one of a live process, and anything else, stays.
#[test]
fn only_folders_of_dead_processes_are_swept() {
    let w = world();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let make = |name: String| {
        let path = w.root.join(name);
        fs::create_dir(&path).unwrap();
        path
    };
    let left = make(format!("pacer-grant-{dead}-x"));
    let kept = [
        make(format!("pacer-grant-{}-x", std::process::id())),
        make("pacer-grant-0-x".into()),
        make("pacer-grant-nope-x".into()),
        make(format!("other-{dead}-x")),
    ];
    let link = w.root.join(format!("pacer-grant-{dead}-link"));
    std::os::unix::fs::symlink(&kept[3], &link).unwrap();
    sweep(&w.root);
    assert!(!left.exists());
    assert!(kept.iter().all(|p| p.exists()) && link.exists());
}
