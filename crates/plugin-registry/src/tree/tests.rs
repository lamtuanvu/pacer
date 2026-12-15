#![allow(clippy::unwrap_used)]
use super::*;
use std::time::Duration;

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(home.join(".pacer")).unwrap();
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("src/a.txt"), "hello").unwrap();
    std::fs::create_dir_all(work.join(".git")).unwrap();
    std::fs::write(work.join(".git/config"), "secret").unwrap();
    Fixture {
        _dir: dir,
        home,
        work,
    }
}

fn broker(f: &Fixture, mode: TreeMode) -> TreeBroker {
    TreeBroker::prepare(
        &f.home,
        &f.home.join(".pacer"),
        &[TreeGrant {
            name: "worktree".into(),
            path: f.work.clone(),
            mode,
        }],
        Instant::now() + Duration::from_secs(30),
    )
    .unwrap()
}

fn call(b: &TreeBroker, method: &str, params: Value) -> Result<Value, String> {
    b.answer(&format!("capability.fs.tree.{method}"), &params)
        .map_err(|e| format!("{}: {}", e.code, e.message))
}

#[test]
fn list_and_read_stay_inside_the_tree() {
    let f = fixture();
    let b = broker(&f, TreeMode::Read);
    let listed = call(&b, "list", json!({"tree": "tree-0"})).unwrap();
    let names: Vec<&str> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["src"], ".git is never listed");
    let read = call(&b, "read", json!({"tree": "tree-0", "path": "src/a.txt"})).unwrap();
    assert_eq!(read["size"], 5);
    for bad in [
        "../x",
        "src/../../x",
        "/etc/passwd",
        ".git/config",
        "src//a.txt",
        ".GIT/config",
    ] {
        let e = call(&b, "read", json!({"tree": "tree-0", "path": bad})).unwrap_err();
        assert!(e.starts_with("capability_denied"), "{bad}: {e}");
    }
}

#[test]
fn links_are_refused() {
    let f = fixture();
    std::fs::write(f.home.join("secret"), "s").unwrap();
    std::os::unix::fs::symlink(f.home.join("secret"), f.work.join("src/link")).unwrap();
    std::fs::hard_link(f.home.join("secret"), f.work.join("src/hard")).unwrap();
    let b = broker(&f, TreeMode::Read);
    for p in ["src/link", "src/hard"] {
        let e = call(&b, "read", json!({"tree": "tree-0", "path": p})).unwrap_err();
        assert!(e.starts_with("capability_denied"), "{p}: {e}");
    }
    let listed = call(&b, "list", json!({"tree": "tree-0", "path": "src"})).unwrap();
    let link = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "link")
        .unwrap();
    assert_eq!(link["kind"], "symlink");
}

#[test]
fn writes_need_a_read_write_grant_and_are_atomic() {
    let f = fixture();
    let ro = broker(&f, TreeMode::Read);
    let e = call(
        &ro,
        "write",
        json!({"tree": "tree-0", "path": "n.txt", "base64": "aGk="}),
    )
    .unwrap_err();
    assert!(e.contains("read-only"), "{e}");
    let rw = broker(&f, TreeMode::ReadWrite);
    call(
        &rw,
        "write",
        json!({"tree": "tree-0", "path": "deep/er/n.txt", "base64": "aGk="}),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(f.work.join("deep/er/n.txt")).unwrap(),
        "hi"
    );
    let e = call(
        &rw,
        "write",
        json!({"tree": "tree-0", "path": ".git/x", "base64": "aGk="}),
    )
    .unwrap_err();
    assert!(e.starts_with("capability_denied"), "{e}");
    let e = call(
        &rw,
        "write",
        json!({"tree": "tree-0", "path": "n.txt", "base64": "aGk"}),
    )
    .unwrap_err();
    assert!(e.starts_with("invalid_input"), "{e}");
}

#[test]
fn a_swapped_root_stops_the_call() {
    let f = fixture();
    let b = broker(&f, TreeMode::Read);
    let moved = f.work.with_file_name("moved");
    std::fs::rename(&f.work, &moved).unwrap();
    std::fs::create_dir(&f.work).unwrap();
    let e = call(&b, "list", json!({"tree": "tree-0"})).unwrap_err();
    assert!(e.contains("changed since the call started"), "{e}");
}

#[test]
fn the_home_and_pacer_data_are_never_granted() {
    let f = fixture();
    for path in [
        f.home.clone(),
        f.home.join(".pacer"),
        f.home.parent().unwrap().to_path_buf(),
        f.work.join(".git"),
    ] {
        let r = TreeBroker::prepare(
            &f.home,
            &f.home.join(".pacer"),
            &[TreeGrant {
                name: "t".into(),
                path: path.clone(),
                mode: TreeMode::Read,
            }],
            Instant::now() + Duration::from_secs(5),
        );
        assert!(r.is_err(), "{}", path.display());
    }
    let wt = f.home.join(".pacer/worktrees/repo/task");
    std::fs::create_dir_all(&wt).unwrap();
    assert!(
        TreeBroker::prepare(
            &f.home,
            &f.home.join(".pacer"),
            &[TreeGrant {
                name: "t".into(),
                path: wt,
                mode: TreeMode::ReadWrite
            }],
            Instant::now() + Duration::from_secs(5)
        )
        .is_ok()
    );
}

#[test]
fn a_link_to_the_root_is_not_a_grant() {
    let f = fixture();
    let link = f.work.with_file_name("alias");
    std::os::unix::fs::symlink(&f.work, &link).unwrap();
    let r = TreeBroker::prepare(
        &f.home,
        &f.home.join(".pacer"),
        &[TreeGrant {
            name: "t".into(),
            path: link,
            mode: TreeMode::Read,
        }],
        Instant::now() + Duration::from_secs(5),
    );
    assert!(r.is_err());
}

#[test]
fn pages_continue_after_the_last_name() {
    let f = fixture();
    for n in ["b", "c", "d"] {
        std::fs::write(f.work.join(n), n).unwrap();
    }
    let b = broker(&f, TreeMode::Read);
    let first = call(&b, "list", json!({"tree": "tree-0", "limit": 2})).unwrap();
    assert_eq!(first["next"], "c");
    let second = call(
        &b,
        "list",
        json!({"tree": "tree-0", "limit": 2, "after": "c"}),
    )
    .unwrap();
    assert_eq!(second["entries"][0]["name"], "d");
}

#[test]
fn vcs_spellings_are_caught() {
    for n in [
        ".git",
        ".GIT",
        ".git.",
        ".git ",
        "git~1",
        ".g\u{200d}it",
        ".hg",
    ] {
        assert!(is_vcs_name(n), "{n:?}");
    }
    assert!(!is_vcs_name(".github") && !is_vcs_name("gitignore"));
}
