#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_foundation::{Ctx, api::Code};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
struct Fixture {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    root: std::path::PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        let ctx = Ctx::with(
            dir.path().join("home"),
            dir.path().join("pacer"),
            Default::default(),
            1.0,
        );
        Self {
            _dir: dir,
            ctx,
            root,
        }
    }
    fn index(&self, status: &str) {
        files::write_index(
            &self.root,
            &json!({"v":1,"name":"Design","boards":[entry(status)]}),
        )
        .unwrap();
    }
    async fn open(&self) -> Value {
        ops::project_open(&self.ctx, json!({"path":self.root}))
            .await
            .unwrap()
    }
}
fn entry(status: &str) -> Value {
    json!({"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":400,"h":600,"status":status})
}
fn rev(s: &Value) -> i64 {
    s["project"]["rev"].as_i64().unwrap()
}
fn id(s: &Value) -> &str {
    s["project"]["id"].as_str().unwrap()
}
#[tokio::test]
async fn missing_create_conflict_close_and_reopen_keep_identity() {
    let f = Fixture::new();
    assert_eq!(
        ops::project_open(&f.ctx, json!({"path":f.root}))
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    let s = ops::project_create(&f.ctx, json!({"path":f.root,"name":"Design"}))
        .await
        .unwrap();
    assert_eq!(s["boards"], json!([]));
    assert_eq!(
        fs::metadata(f.root.join("canvas.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        ops::project_create(&f.ctx, json!({"path":f.root,"name":"Design"}))
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    let token = s["project"]["token"].clone();
    ops::project_close(&f.ctx, json!({"id":id(&s)}))
        .await
        .unwrap();
    assert_eq!(
        ops::project_get(&f.ctx, json!({"id":id(&s)}))
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    let again = f.open().await;
    assert_eq!(id(&s), id(&again));
    assert_ne!(again["project"]["token"], token);
}
#[tokio::test]
async fn revisions_restore_verified_before_touch_and_expect_rev() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let first = f.open().await;
    fs::write(f.root.join("one.html"), "second").unwrap();
    let second = f.open().await;
    let revisions = ops::board_revisions(&f.ctx, json!({"id":id(&first),"board":"one"}))
        .await
        .unwrap();
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 2);
    let hash = first["boards"][0]["hash"].as_str().unwrap();
    assert_eq!(hash, files::hash(b"first"));
    assert_eq!(
        ops::board_set(
            &f.ctx,
            json!({"id":id(&first),"board":"one","title":"Changed","expect_rev":rev(&second)-1})
        )
        .await
        .unwrap_err()
        .code,
        Code::Conflict
    );
    let restored = ops::board_restore(
        &f.ctx,
        json!({"id":id(&first),"board":"one","hash":hash,"expect_rev":rev(&second)}),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(f.root.join("one.html")).unwrap(), b"first");
    assert_eq!(rev(&restored), rev(&second) + 1);
    let revisions = ops::board_revisions(&f.ctx, json!({"id":id(&first),"board":"one"}))
        .await
        .unwrap();
    assert_eq!(revisions["revisions"][2]["author"], "restore");
    fs::write(store::blob_path(&f.ctx, hash).unwrap(), "torn").unwrap();
    fs::write(f.root.join("one.html"), "untouched").unwrap();
    assert_eq!(
        ops::board_restore(
            &f.ctx,
            json!({"id":id(&first),"board":"one","hash":hash,"expect_rev":rev(&restored)})
        )
        .await
        .unwrap_err()
        .code,
        Code::NotFound
    );
    assert_eq!(fs::read(f.root.join("one.html")).unwrap(), b"untouched");
}
#[tokio::test]
async fn approvals_are_person_only_content_bound_and_cleared_by_other_status() {
    let mut f = Fixture::new();
    f.index("approved");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let state = f.open().await;
    assert_eq!(state["boards"][0]["status"], "ready");
    let p = json!({"id":id(&state),"board":"one","status":"approved","expect_rev":rev(&state)});
    assert_eq!(
        ops::board_set(&f.ctx, p.clone()).await.unwrap_err().code,
        Code::NotAllowed
    );
    f.ctx
        .env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    let approved = ops::board_set(&f.ctx, p.clone()).await.unwrap();
    assert_eq!(approved["boards"][0]["status"], "approved");
    fs::write(f.root.join("one.html"), "changed").unwrap();
    let changed = f.open().await;
    assert_eq!(changed["boards"][0]["status"], "ready");
    assert!(
        changed["boards"][0]["status_note"]
            .as_str()
            .unwrap()
            .contains("lapsed")
    );
    ops::board_set(
        &f.ctx,
        json!({"id":id(&state),"board":"one","status":"draft","expect_rev":rev(&changed)}),
    )
    .await
    .unwrap();
    assert!(
        store::db(&f.ctx)
            .unwrap()
            .query_row(
                "SELECT hash FROM canvas_approvals WHERE project_id=?",
                [id(&state)],
                |r| r.get::<_, String>(0)
            )
            .is_err()
    );
}
#[test]
fn jail_refuses_escape_hardlinks_broken_links_fifo_and_byte_caps() {
    let f = Fixture::new();
    let outside = f._dir.path().join("outside");
    fs::write(&outside, b"secret").unwrap();
    symlink(&outside, f.root.join("one.html")).unwrap();
    assert_eq!(
        files::read(&f.root, "one.html", 10).unwrap_err().code,
        Code::InvalidInput
    );
    fs::remove_file(f.root.join("one.html")).unwrap();
    fs::hard_link(&outside, f.root.join("one.html")).unwrap();
    assert_eq!(
        files::read(&f.root, "one.html", 10).unwrap_err().code,
        Code::InvalidInput
    );
    symlink(f._dir.path().join("absent"), f.root.join("broken")).unwrap();
    assert!(files::resolve(&f.root, "broken/file").is_err());
    assert!(files::resolve(&f.root, "../outside").is_err());
    let mut file = fs::File::create(f.root.join("large.html")).unwrap();
    use std::io::Write;
    file.write_all(b"12345678901").unwrap();
    assert_eq!(
        files::read(&f.root, "large.html", 10).unwrap_err().code,
        Code::TooLarge
    );
    nix::unistd::mkfifo(&f.root.join("pipe"), nix::sys::stat::Mode::S_IRUSR).unwrap();
    assert_eq!(
        files::read(&f.root, "pipe", 10).unwrap_err().code,
        Code::InvalidInput
    );
    assert_eq!(fs::read(outside).unwrap(), b"secret");
}
#[test]
fn debounce_and_poll_have_an_injected_clock_without_sleeps() {
    let mut t = watch::Timing::default();
    assert!(t.due(0.0));
    t.poke(1.0);
    assert!(!t.due(1.1));
    assert!(t.due(1.13));
    assert!(!t.due(6.12));
    assert!(t.due(6.14));
    for i in 0..11 {
        t.poke(7.0 + f64::from(i) / 10.0);
    }
    assert!(t.due(8.01));
}
fn fake_worktree(main: &Path, work: &Path) {
    fs::create_dir_all(main.join(".git/worktrees/task")).unwrap();
    fs::create_dir_all(work).unwrap();
    fs::write(main.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(main.join(".git/worktrees/task/commondir"), "../..\n").unwrap();
    fs::write(
        main.join(".git/worktrees/task/HEAD"),
        "ref: refs/heads/topic\n",
    )
    .unwrap();
    fs::write(
        work.join(".git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/task").display()),
    )
    .unwrap();
}
#[tokio::test]
async fn same_identity_task_view_scoped_access_and_repository_hold() {
    let f = Fixture::new();
    let main = f._dir.path().join("main");
    let work = f._dir.path().join("work");
    fake_worktree(&main, &work);
    let base = main.join("design");
    let copy = work.join("design");
    fs::create_dir_all(&base).unwrap();
    fs::create_dir_all(&copy).unwrap();
    for root in [&base, &copy] {
        files::write_index(
            root,
            &json!({"v":1,"name":"Design","boards":[entry("draft")]}),
        )
        .unwrap();
    }
    fs::write(base.join("one.html"), "base").unwrap();
    fs::write(copy.join("one.html"), "incoming").unwrap();
    let tid = "t-20261211-100000-aaaa";
    pacer_store::TaskStore::open(&f.ctx.pacer_home).unwrap().insert(&json!({"id":tid,"rev":1,"state":"done","createdAt":1.0,"brief":{"repo":main,"goal":"design"},"attempts":[],"worktree":work,"executor":"fixture"}),1.0).unwrap();
    let first = ops::project_open(&f.ctx, json!({"path":base}))
        .await
        .unwrap();
    let second = ops::project_open(&f.ctx, json!({"path":copy}))
        .await
        .unwrap();
    assert_eq!(id(&first), id(&second));
    assert_eq!(second["views"].as_array().unwrap().len(), 2);
    assert_eq!(second["boards"].as_array().unwrap().len(), 2);
    assert_eq!(second["boards"][1]["incoming"], true);
    let mut executor = f.ctx.clone();
    executor.env.insert("PACER_ROLE".into(), "executor".into());
    executor.env.insert("PACER_TASK_ID".into(), tid.into());
    let b = ops::board_get(&executor, json!({"id":id(&first),"board":"one"}))
        .await
        .unwrap();
    assert_eq!(b["view"], format!("task:{tid}"));
    assert_eq!(
        ops::project_close(&executor, json!({"id":id(&first)}))
            .await
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
    assert_eq!(
        ops::project_open(&executor, json!({"path":f.root}))
            .await
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
    use pacer_config_ops::repo_ops::RepoHolds;
    assert!(
        watch::CanvasHolds
            .hold(
                &f.ctx,
                &pacer_repos::repo_key_for(
                    &f.ctx.pacer_home,
                    main.canonicalize().unwrap().to_str().unwrap()
                )
            )
            .is_some()
    );
}
#[tokio::test]
async fn malformed_index_keeps_last_good_boards_across_restart_and_diff_is_once() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let state = f.open().await;
    let before = pacer_store::read_latest(&f.ctx)["seq"].as_u64().unwrap();
    f.open().await;
    assert_eq!(pacer_store::read_latest(&f.ctx)["seq"], before);
    fs::write(f.root.join("one.html"), "second").unwrap();
    f.open().await;
    assert_eq!(pacer_store::read_latest(&f.ctx)["seq"], before + 1);
    fs::write(f.root.join("canvas.json"), "{").unwrap();
    let broken = f.open().await;
    assert!(broken["project"]["indexError"].is_string());
    assert_eq!(broken["boards"].as_array().unwrap().len(), 1);
    assert_eq!(rev(&broken), rev(&state) + 1);
    let db = store::db(&f.ctx).unwrap();
    let scanned = scan::scan(&f.ctx, &db, id(&state)).unwrap();
    assert_eq!(scanned["boards"].as_array().unwrap().len(), 1);
}
#[tokio::test]
async fn export_refuses_bad_targets_and_copies_only_listed_boards_and_assets() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    fs::write(f.root.join("unlisted.html"), "hidden").unwrap();
    fs::create_dir(f.root.join("system")).unwrap();
    fs::write(f.root.join("system/font.woff"), "font").unwrap();
    let state = f.open().await;
    let out = f._dir.path().join("export");
    let p = |out: &Path| json!({"id":id(&state),"out":out});
    assert_eq!(
        ops::project_export(&f.ctx, p(&f.root.join("nested")))
            .await
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    fs::create_dir(&out).unwrap();
    fs::write(out.join("occupied"), "x").unwrap();
    assert_eq!(
        ops::project_export(&f.ctx, p(&out)).await.unwrap_err().code,
        Code::Conflict
    );
    fs::remove_file(out.join("occupied")).unwrap();
    let result = ops::project_export(&f.ctx, p(&out)).await.unwrap();
    assert_eq!(result["files"], 4);
    assert_eq!(fs::read(out.join("one.html")).unwrap(), b"first");
    assert!(out.join("system/font.woff").exists());
    assert!(!out.join("unlisted.html").exists());
    let comments: Value =
        serde_json::from_slice(&fs::read(out.join("comments.json")).unwrap()).unwrap();
    assert_eq!(comments["threads"], json!([]));
}

#[test]
fn concurrent_index_mutations_have_one_winner_and_unknown_params_are_stripped() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let s = runtime.block_on(f.open());
    let results = std::thread::scope(|scope| {
        let calls:Vec<_>=["A","B"].into_iter().map(|title|{let ctx=&f.ctx;let s=&s;scope.spawn(move||{
            tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(ops::board_set(ctx,json!({"id":id(s),"board":"one","expect_rev":rev(s),"title":title,"future_field":true})))
        })}).collect();
        calls
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .next()
            .unwrap()
            .code,
        Code::Conflict
    );
}

#[test]
fn intermediate_links_and_swaps_cannot_escape_reads_writes_or_listings() {
    let f = Fixture::new();
    let outside = f._dir.path().join("outside-dir");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret"), b"secret").unwrap();
    symlink(&outside, f.root.join("linked")).unwrap();
    assert!(files::read(&f.root, "linked/secret", 100).is_err());
    assert!(files::read_path(&f.root.join("linked/secret"), 100).is_err());
    assert!(files::atomic(&f.root.join("linked/secret"), b"bad").is_err());
    assert!(files::mkdir(&f.root.join("linked/created")).is_err());
    assert!(!outside.join("created").exists());
    let root = crate::jail::root(&f.root).unwrap();
    assert!(crate::jail::write(&root, "linked/secret", b"bad", 0o600, None, false).is_err());
    assert!(crate::jail::directory(&root, Path::new("linked"), None).is_err());

    fs::create_dir(f.root.join("boards")).unwrap();
    fs::write(f.root.join("boards/secret"), b"inside").unwrap();
    let held = crate::jail::directory(&root, Path::new("boards"), None).unwrap();
    // Swap after the directory has been opened, before the actual file operation.
    fs::rename(f.root.join("boards"), f.root.join("original")).unwrap();
    symlink(&outside, f.root.join("boards")).unwrap();
    assert!(files::read(&f.root, "boards/secret", 100).is_err());
    assert!(crate::jail::write(&root, "boards/secret", b"bad", 0o600, None, false).is_err());
    crate::jail::write(&held, "secret", b"pinned", 0o600, None, false).unwrap();
    assert_eq!(crate::jail::list(&held).unwrap().len(), 1);
    assert_eq!(fs::read(f.root.join("original/secret")).unwrap(), b"pinned");
    assert_eq!(fs::read(outside.join("secret")).unwrap(), b"secret");
}

#[tokio::test]
async fn restore_preserves_mode_defaults_missing_file_and_refuses_missing_parent() {
    let f = Fixture::new();
    fs::create_dir(f.root.join("boards")).unwrap();
    let mut board = entry("draft");
    board["file"] = "boards/one.html".into();
    files::write_index(&f.root, &json!({"v":1,"name":"Design","boards":[board]})).unwrap();
    let dest = f.root.join("boards/one.html");
    fs::write(&dest, "first").unwrap();
    let state = f.open().await;
    let mut p = json!({"id":id(&state),"board":"one","hash":files::hash(b"first")});
    for mode in [0o644, 0o751] {
        fs::set_permissions(&dest, fs::Permissions::from_mode(mode)).unwrap();
        fs::write(&dest, "changed").unwrap();
        p["expect_rev"] = rev(&f.open().await).into();
        ops::board_restore(&f.ctx, p.clone()).await.unwrap();
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            mode
        );
        assert_eq!(fs::read(&dest).unwrap(), b"first");
    }
    fs::remove_file(&dest).unwrap();
    p["expect_rev"] = rev(&f.open().await).into();
    ops::board_restore(&f.ctx, p.clone()).await.unwrap();
    assert_eq!(
        fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o644
    );
    fs::remove_dir_all(f.root.join("boards")).unwrap();
    p["expect_rev"] = rev(&f.open().await).into();
    let e = ops::board_restore(&f.ctx, p.clone()).await.unwrap_err();
    assert_eq!(e.code, Code::NotFound);
    assert_eq!(e.message, "the board's folder no longer exists");
    assert!(!f.root.join("boards").exists());
    fs::write(f.root.join("boards"), "no longer a folder").unwrap();
    p["expect_rev"] = rev(&f.open().await).into();
    let error = ops::board_restore(&f.ctx, p.clone()).await.unwrap_err();
    assert_eq!(error.code, Code::NotFound);
    assert_eq!(error.message, "the board's folder no longer exists");
    fs::remove_file(f.root.join("boards")).unwrap();
    fs::create_dir(f.root.join("boards")).unwrap();
    fs::create_dir(&dest).unwrap();
    p["expect_rev"] = rev(&f.open().await).into();
    assert_eq!(
        ops::board_restore(&f.ctx, p).await.unwrap_err().code,
        Code::InvalidInput
    );
    assert_eq!(fs::read_dir(f.root.join("boards")).unwrap().count(), 1);
    fs::remove_dir(&dest).unwrap();
    symlink(f.root.join("canvas.json"), &dest).unwrap();
    let anchor = crate::jail::root(&f.root).unwrap();
    assert_eq!(
        crate::jail::restore(&anchor, "boards/one.html", b"bad")
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    let new_root = f._dir.path().join("missing/nested/project");
    files::write_index(&new_root, &json!({"v":1,"name":"New","boards":[]})).unwrap();
    assert_eq!(files::index(&new_root).unwrap()["name"], "New");
    assert_eq!(
        fs::metadata(new_root.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[tokio::test]
async fn unchanged_signatures_skip_board_and_index_reads_and_changes_invalidate() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let state = f.open().await;
    let reads = || {
        (
            signatures::reads(&f.root.canonicalize().unwrap(), "one.html"),
            signatures::reads(&f.root.canonicalize().unwrap(), "canvas.json"),
        )
    };
    let initial = reads();
    for _ in 0..3 {
        f.open().await;
    }
    assert_eq!(reads(), initial);
    // Same length and mtime still invalidates on ctime (the full TS signature).
    let path = f.root.join("one.html");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "other").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let changed = f.open().await;
    assert_ne!(changed["boards"][0]["hash"], state["boards"][0]["hash"]);
    assert_eq!(reads(), (initial.0 + 1, initial.1));
    let mut idx = files::index(&f.root).unwrap();
    idx["name"] = "Changed".into();
    files::write_index(&f.root, &idx).unwrap();
    f.open().await;
    assert_eq!(reads(), (initial.0 + 1, initial.1 + 1));
    // Replacing with identical bytes still changes inode and invalidates.
    fs::write(f.root.join("replacement"), "other").unwrap();
    fs::rename(f.root.join("replacement"), &path).unwrap();
    f.open().await;
    assert_eq!(reads().0, initial.0 + 2);
    fs::write(&path, "longer").unwrap();
    f.open().await;
    assert_eq!(reads().0, initial.0 + 3);
    fs::remove_file(&path).unwrap();
    symlink(f.root.join("canvas.json"), &path).unwrap();
    assert_eq!(f.open().await["boards"][0]["problem"], "missing_file");
}

#[tokio::test]
async fn person_export_keeps_drafts_modes_and_skips_special_files() {
    use std::os::unix::net::UnixListener;
    let mut f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    fs::create_dir_all(f.root.join("system/nested")).unwrap();
    fs::write(f.root.join("system/nested/font"), "font").unwrap();
    nix::unistd::mkfifo(&f.root.join("system/pipe"), nix::sys::stat::Mode::S_IRUSR).unwrap();
    // Use a short temp directory for a real socket, then rename into the assets tree.
    // `/tmp` keeps the socket path short on macOS, but rename needs the same device as the fixture
    // (TMPDIR may be a tmpfs on Linux), so fall back to the fixture's own temp directory.
    let same_device = |a: &Path, b: &Path| {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b)) if a.dev() == b.dev())
    };
    let short = if same_device(Path::new("/tmp"), &f.root) {
        tempfile::tempdir_in("/tmp").unwrap()
    } else {
        tempfile::tempdir_in(f.root.parent().unwrap()).unwrap()
    };
    let _socket = UnixListener::bind(short.path().join("sock")).unwrap();
    fs::rename(short.path().join("sock"), f.root.join("system/sock")).unwrap();
    symlink(f.root.join("one.html"), f.root.join("system/link")).unwrap();
    let state = f.open().await;
    let db = store::db(&f.ctx).unwrap();
    db.execute_batch("CREATE TABLE canvas_threads(id TEXT,project_id TEXT,anchor TEXT,state TEXT,delivery TEXT,rev INTEGER,created_at REAL,updated_at REAL); CREATE TABLE canvas_comments(id TEXT,thread_id TEXT,author TEXT,text TEXT,at REAL,revision TEXT,seq INTEGER,sent INTEGER,delivered INTEGER);").unwrap();
    db.execute(
        "INSERT INTO canvas_threads VALUES('thread',?1,?2,'open','queued',1,1,1)",
        rusqlite::params![
            id(&state),
            json!({"view":"base","board":"one","file":"one.html"}).to_string()
        ],
    )
    .unwrap();
    db.execute_batch("INSERT INTO canvas_comments VALUES('draft','thread','human','private draft',1,NULL,1,0,0); INSERT INTO canvas_comments VALUES('agent','thread','agent','agent reply',2,NULL,2,1,1);").unwrap();
    f.ctx
        .env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    let out = f._dir.path().join("export-person");
    ops::project_export(&f.ctx, json!({"id":id(&state),"out":out}))
        .await
        .unwrap();
    let comments: Value =
        serde_json::from_slice(&fs::read(out.join("comments.json")).unwrap()).unwrap();
    assert_eq!(
        comments["threads"][0]["comments"][0]["text"],
        "private draft"
    );
    assert_eq!(comments["threads"][0]["comments"][0]["unsent"], true);
    for rel in ["canvas.json", "one.html", "system/nested/font"] {
        assert_eq!(
            fs::metadata(out.join(rel)).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
    for rel in ["", "system", "system/nested"] {
        assert_eq!(
            fs::metadata(out.join(rel)).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    assert_eq!(
        fs::metadata(out.join("comments.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    for rel in ["system/pipe", "system/sock", "system/link"] {
        assert!(fs::symlink_metadata(out.join(rel)).is_err());
    }
    f.ctx.env.remove("PACER_INTERNAL_MSG_CALLER_AUTH");
    let out = f._dir.path().join("export-agent");
    ops::project_export(&f.ctx, json!({"id":id(&state),"out":out}))
        .await
        .unwrap();
    let comments: Value =
        serde_json::from_slice(&fs::read(out.join("comments.json")).unwrap()).unwrap();
    // Removing the unsent human comment also removes the remaining agent-only thread.
    assert_eq!(comments["threads"], json!([]));
}

#[tokio::test]
async fn export_rechecks_new_target_and_refuses_dangling_listed_board() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let state = f.open().await;
    let out = f._dir.path().join("occupied-after-create");
    let error = files::export_prepared(&f.ctx, id(&state), &f.root, &out, None, |out| {
        fs::write(out.join("raced"), "keep").unwrap();
    })
    .unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(fs::read(out.join("raced")).unwrap(), b"keep");
    assert!(!out.join("canvas.json").exists());
    let out = f._dir.path().join("swapped-target");
    let outside = f._dir.path().join("outside-target");
    fs::create_dir(&outside).unwrap();
    let error = files::export_prepared(&f.ctx, id(&state), &f.root, &out, None, |out| {
        fs::remove_dir(out).unwrap();
        symlink(&outside, out).unwrap();
    })
    .unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(f.root.join("one.html")).unwrap();
    symlink(f.root.join("missing"), f.root.join("one.html")).unwrap();
    let out = f._dir.path().join("dangling-export");
    assert_eq!(
        ops::project_export(&f.ctx, json!({"id":id(&state),"out":out}))
            .await
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    assert!(!out.exists());
}

#[test]
fn export_file_cap_counts_index_without_assets_directory() {
    let f = Fixture::new();
    let mut boards = Vec::new();
    for n in 0..9_999 {
        let file = format!("b{n}.html");
        fs::write(f.root.join(&file), "board").unwrap();
        let mut board = entry("draft");
        board["id"] = json!(format!("b{n}"));
        board["file"] = json!(file);
        boards.push(board);
    }
    assert!(!f.root.join("system").exists());
    files::write_index(&f.root, &json!({"v":1,"name":"Cap","boards":boards})).unwrap();
    let out = f._dir.path().join("allowed");
    let result = files::export(&f.ctx, "cap", &f.root, &out, None).unwrap();
    assert_eq!(result["files"], 10_001); // comments.json is written after the capped sources.
    let mut board = entry("draft");
    board["id"] = json!("last");
    board["file"] = json!("last.html");
    fs::write(f.root.join("last.html"), "last").unwrap();
    boards.push(board);
    files::write_index(&f.root, &json!({"v":1,"name":"Cap","boards":boards})).unwrap();
    let out = f._dir.path().join("refused");
    let error = files::export(&f.ctx, "cap", &f.root, &out, None).unwrap_err();
    assert_eq!(error.code, Code::TooLarge);
    assert_eq!(error.message, "export is limited to 10000 files");
    assert!(!out.exists());
}

#[tokio::test]
async fn literal_unix_backslash_filename_scans_and_reads() {
    let f = Fixture::new();
    let name = r"one\draft.html";
    let mut board = entry("draft");
    board["file"] = json!(name);
    files::write_index(&f.root, &json!({"v":1,"name":"Design","boards":[board]})).unwrap();
    fs::write(f.root.join(name), b"literal backslash").unwrap();
    let state = f.open().await;
    assert_eq!(
        state["boards"][0]["hash"],
        files::hash(b"literal backslash")
    );
    assert_eq!(
        files::read(&f.root, name, 100).unwrap(),
        b"literal backslash"
    );
    let anchor = jail::root(&f.root).unwrap();
    for bad in ["../outside", "/absolute", "nul\0.html", "a/../one.html"] {
        assert!(jail::read(&anchor, bad).is_err(), "{bad:?}");
    }
    symlink(&f.root, f.root.join("link")).unwrap();
    assert!(jail::read(&anchor, &format!("link/{name}")).is_err());
}

#[tokio::test]
async fn canvas_hold_discovery_failure_refuses_removal() {
    canvas_hold_failure(true).await;
}
#[tokio::test]
async fn canvas_hold_database_failure_refuses_removal() {
    canvas_hold_failure(false).await;
}
async fn canvas_hold_failure(discovery: bool) {
    watch::register_holds();
    let f = Fixture::new();
    f.index("draft");
    let s = f.open().await;
    let db = store::db(&f.ctx).unwrap();
    if discovery {
        // Opening the DB succeeds; the checkout discovery query fails.
        db.execute(
            "UPDATE canvas_projects SET common_dir=?,rel_path='' WHERE id=?",
            rusqlite::params![f.root.to_str(), id(&s)],
        )
        .unwrap();
        db.execute_batch("DROP TABLE canvas_checkouts; CREATE TABLE canvas_checkouts(dummy TEXT)")
            .unwrap();
    }
    drop(db);
    if !discovery {
        fs::rename(
            f.ctx.pacer_home.join("state/tasks.db"),
            f.ctx.pacer_home.join("state/saved.db"),
        )
        .unwrap();
        fs::create_dir(f.ctx.pacer_home.join("state/tasks.db")).unwrap();
    }
    let before = fs::read(f.ctx.pacer_home.join("state/repos.json")).ok();
    let error =
        pacer_config_ops::repo_ops::repo_remove(&f.ctx, json!({"key":"github.com/fail/closed"}))
            .await
            .unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(error.message, "cannot verify canvas repository holds");
    assert_eq!(
        fs::read(f.ctx.pacer_home.join("state/repos.json")).ok(),
        before
    );
}

#[tokio::test]
async fn failed_project_scan_does_not_block_another_projects_publication() {
    project_failure_isolation(true).await;
}
#[tokio::test]
async fn failed_project_scan_does_not_block_another_projects_list() {
    project_failure_isolation(false).await;
}
async fn project_failure_isolation(poll: bool) {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "A").unwrap();
    let a = f.open().await;
    let b_root = f._dir.path().join("project-b");
    fs::create_dir(&b_root).unwrap();
    files::write_index(&b_root, &files::index(&f.root).unwrap()).unwrap();
    fs::write(b_root.join("one.html"), "B").unwrap();
    let mut later = f.ctx.clone();
    later.now += 1.0;
    let b = ops::project_open(&later, json!({"path":b_root}))
        .await
        .unwrap();
    let db = store::db(&f.ctx).unwrap();
    db.execute_batch(&format!("CREATE TRIGGER fail_a BEFORE UPDATE ON canvas_view_index WHEN OLD.project_id='{}' BEGIN SELECT RAISE(FAIL,'fixture scan A failure'); END", id(&a))).unwrap();
    assert!(scan::state(&f.ctx, id(&a)).is_err());
    fs::write(b_root.join("one.html"), "B edited").unwrap();
    if poll {
        watch::CanvasLoop::new(later.clone()).poll(&later).unwrap();
    } else {
        let listed = ops::project_list(&later, json!({})).await.unwrap();
        assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
        assert_eq!(listed["projects"][0]["id"], id(&b));
    }
    let events = fs::read_to_string(f.ctx.pacer_home.join("link/outbox.jsonl")).unwrap();
    let published: Vec<Value> = events
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        published
            .iter()
            .filter(|e| e["envelope"]["data"]["value"]["hash"] == files::hash(b"B edited"))
            .count(),
        1
    );
    let listed = ops::project_list(&later, json!({})).await.unwrap();
    assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
    assert_eq!(listed["projects"][0]["id"], id(&b));
}

#[test]
fn bump_serializes_expectation_without_the_canvas_file_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WAIT_A: AtomicBool = AtomicBool::new(false);
    static WAIT_B: AtomicBool = AtomicBool::new(false);
    fn busy(wait: &AtomicBool, n: i32) -> bool {
        wait.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(1));
        n < 10_000
    }
    let f = Fixture::new();
    f.index("draft");
    let db = store::db(&f.ctx).unwrap();
    let id = project::open(&f.ctx, &db, &f.root, None).unwrap();
    let expected = store::project(&db, &id).unwrap()["rev"].as_i64().unwrap();
    // A shared reader keeps either autocommit UPDATEs or the first IMMEDIATE
    // transaction's COMMIT waiting, until both writers have reached contention.
    db.execute_batch("PRAGMA journal_mode=DELETE; BEGIN; SELECT * FROM canvas_projects;")
        .unwrap();
    let path = f.ctx.pacer_home.join("state/tasks.db");
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = [true, false]
            .into_iter()
            .map(|first| {
                let path = &path;
                let id = &id;
                scope.spawn(move || {
                    let mut writer = rusqlite::Connection::open(path).unwrap();
                    writer
                        .busy_handler(Some(if first {
                            |n| busy(&WAIT_A, n)
                        } else {
                            |n| busy(&WAIT_B, n)
                        }))
                        .unwrap();
                    store::bump(&writer, id, Some(expected))
                })
            })
            .collect();
        let start = std::time::Instant::now();
        while !(WAIT_A.load(Ordering::SeqCst) && WAIT_B.load(Ordering::SeqCst))
            && start.elapsed().as_secs() < 5
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        db.execute_batch("COMMIT").unwrap();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(WAIT_A.load(Ordering::SeqCst) && WAIT_B.load(Ordering::SeqCst));
        results
    });
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results.into_iter().find_map(Result::err).unwrap().code,
        Code::Conflict
    );
    assert_eq!(store::project(&db, &id).unwrap()["rev"], expected + 1);
}

#[test]
fn parsed_index_and_written_bytes_keep_typescript_key_order() {
    let f = Fixture::new();
    let raw = br#"{"system":{"sourceHash":"hash","source":"src","extra":0},"kind":"design","assets":"system","sections":[{"title":"Section","id":"s","extra":0}],"boards":[{"variantOf":"one","status":"draft","viewport":"phone","section":"s","h":600,"w":400,"y":0,"x":0,"title":"Two","file":"two.html","id":"two"},{"status":"draft","h":600,"w":400,"y":0,"x":0,"title":"One","file":"one.html","id":"one"}],"name":"Design","v":1}"#;
    let parsed = schema::parse(raw).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys(&parsed),
        [
            "v", "name", "boards", "sections", "assets", "kind", "system"
        ]
    );
    assert_eq!(
        keys(&parsed["boards"][0]),
        [
            "id",
            "file",
            "title",
            "x",
            "y",
            "w",
            "h",
            "section",
            "viewport",
            "status",
            "variantOf"
        ]
    );
    assert_eq!(keys(&parsed["sections"][0]), ["id", "title"]);
    assert_eq!(keys(&parsed["system"]), ["source", "sourceHash"]);
    let hash = files::write_index(&f.root, &parsed).unwrap();
    let mut expected = serde_json::to_vec_pretty(&parsed).unwrap();
    expected.push(b'\n');
    assert_eq!(fs::read(f.root.join("canvas.json")).unwrap(), expected);
    assert_eq!(hash, files::hash(&expected));
}

#[tokio::test]
async fn views_use_locale_order_instead_of_byte_order() {
    let f = Fixture::new();
    f.index("draft");
    let s = f.open().await;
    let db = store::db(&f.ctx).unwrap();
    db.execute(
        "UPDATE canvas_projects SET common_dir=?,rel_path='' WHERE id=?",
        rusqlite::params![f.root.to_str(), id(&s)],
    )
    .unwrap();
    for (n, name) in ["Z", "a", "A", "a-b", "a_b"].into_iter().enumerate() {
        let path = f._dir.path().join(format!("checkout-{n}"));
        fs::create_dir(&path).unwrap();
        db.execute(
            "INSERT INTO canvas_checkouts(project_id,root,name) VALUES(?,?,?)",
            rusqlite::params![id(&s), path.to_str(), name],
        )
        .unwrap();
    }
    let views = views::discover(&f.ctx, &db, &store::project(&db, id(&s)).unwrap()).unwrap();
    let names: Vec<_> = views.iter().map(|v| v["view"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "base",
            "checkout:a",
            "checkout:A",
            "checkout:a_b",
            "checkout:a-b",
            "checkout:Z"
        ]
    );
}

#[tokio::test]
async fn copied_authority_and_scope_refusals_match_typescript_exactly() {
    let f = Fixture::new();
    f.index("draft");
    let s = f.open().await;
    for (params, message) in [
        (
            json!({"status":"approved"}),
            "Setting a board's status to approved is for the person; agent callers cannot approve.",
        ),
        (
            json!({"status":"ready","override_findings":true}),
            "Overriding a board's blocking findings is for the person; agent callers fix them instead.",
        ),
    ] {
        let mut p = json!({"id":id(&s),"board":"one","expect_rev":rev(&s)});
        p.as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        let error = ops::board_set(&f.ctx, p).await.unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::NotAllowed, message)
        );
    }
    let error = ops::project_set(&f.ctx, json!({"id":id(&s),"send_mode":"batch"}))
        .await
        .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            Code::NotAllowed,
            "Canvas project settings are for the person."
        )
    );
    let mut executor = f.ctx.clone();
    executor.env.insert("PACER_ROLE".into(), "executor".into());
    for op in [ops::project_close, ops::board_remove, ops::board_restore] {
        let error = op(
            &executor,
            json!({"id":id(&s),"board":"one","hash":"a".repeat(64),"expect_rev":rev(&s)}),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (
                Code::NotAllowed,
                "PACER_ROLE=executor: closing a canvas project and removing or restoring a board are for the person and the planner."
            )
        );
    }
    let error = project::scope(&executor).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            Code::NotAllowed,
            "PACER_ROLE=executor: canvas projects are limited to your own worktree, and it is unknown."
        )
    );
    let tid = "t-20261211-100000-bbbb";
    pacer_store::TaskStore::open(&f.ctx.pacer_home).unwrap().insert(&json!({"id":tid,"rev":1,"state":"done","createdAt":1.0,"brief":{"goal":"fixture","repo":f.root},"attempts":[],"worktree":f.root,"executor":"fixture"}),1.0).unwrap();
    executor.env.insert("PACER_TASK_ID".into(), tid.into());
    let error = project::allowed(&executor, f._dir.path()).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            Code::NotAllowed,
            "PACER_ROLE=executor: canvas projects and exports are limited to paths inside your own worktree."
        )
    );
}

#[tokio::test]
async fn approval_missing_board_refusal_matches_typescript() {
    approval_content_refusal(false).await;
}
#[tokio::test]
async fn approval_oversize_board_refusal_matches_typescript() {
    approval_content_refusal(true).await;
}
async fn approval_content_refusal(oversize: bool) {
    let mut f = Fixture::new();
    f.index("draft");
    f.ctx
        .env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    if oversize {
        fs::File::create(f.root.join("one.html"))
            .unwrap()
            .set_len(files::BOARD_LIMIT as u64 + 1)
            .unwrap();
    }
    let s = f.open().await;
    let before = fs::read(f.root.join("canvas.json")).unwrap();
    let error = ops::board_set(
        &f.ctx,
        json!({"id":id(&s),"board":"one","status":"approved","expect_rev":rev(&s)}),
    )
    .await
    .unwrap_err();
    let (code, message) = if oversize {
        (
            Code::TooLarge,
            format!(
                "one.html is larger than {} bytes and cannot be approved",
                files::BOARD_LIMIT
            ),
        )
    } else {
        (
            Code::InvalidInput,
            "one.html cannot be read, so it cannot be approved".to_owned(),
        )
    };
    assert_eq!((error.code, error.message), (code, message));
    assert_eq!(fs::read(f.root.join("canvas.json")).unwrap(), before);
    assert_eq!(
        store::project(&store::db(&f.ctx).unwrap(), id(&s)).unwrap()["rev"],
        rev(&s)
    );
}
#[tokio::test]
async fn override_without_gated_status_refusal_matches_typescript() {
    let mut f = Fixture::new();
    f.index("draft");
    f.ctx
        .env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    let s = f.open().await;
    for status in [json!("draft"), Value::Null] {
        let mut p =
            json!({"id":id(&s),"board":"one","expect_rev":rev(&s),"override_findings":false});
        if !status.is_null() {
            p["status"] = status;
        }
        let error = ops::board_set(&f.ctx, p).await.unwrap_err();
        assert_eq!(error.code, Code::InvalidInput);
        assert_eq!(
            error.message,
            "override_findings applies when the status is set to ready or approved"
        );
    }
}

#[test]
fn check_answers_are_strict_and_plain_and_failed_plugins_are_separate() {
    let good = json!({"findings":[{"rule":"a","message":"\u{1b}[31mRed\ntext\u{202e}","severity":"warn"}]});
    let got = check::validate_answer("fx-good", good).unwrap();
    assert_eq!(got[0]["message"], "Red text");
    assert_eq!(got[0]["plugin"], "fx-good");
    for bad in [
        json!({"findings":[],"extra":1}),
        json!({"findings":[{"rule":"a","message":"b","severity":"error"}]}),
        json!({"findings":vec![json!({"rule":"a","message":"b","severity":"info"});201]}),
    ] {
        assert!(check::validate_answer("fx-bad", bad).is_none());
    }
}
#[test]
fn findings_ids_are_stable_duplicate_safe_and_hash_independent() {
    let drafts = vec![json!({"plugin":"fx","rule":"r","message":"m","severity":"block"}); 2];
    let a = findings::with_ids("p", "base", "b", "a", drafts.clone());
    let b = findings::with_ids("p", "base", "b", "b", drafts);
    assert_eq!(a[0]["id"], b[0]["id"]);
    assert_ne!(a[0]["id"], a[1]["id"]);
}

#[tokio::test]
async fn a_hanging_checker_keeps_the_other_plugins_findings_and_kind_memory() {
    let mut f = Fixture::new();
    f.ctx.env.insert("PATH".into(), "/usr/bin:/bin".into());
    f.index("draft");
    let mut i = files::index(&f.root).unwrap();
    i["kind"] = json!("design");
    files::write_index(&f.root, &i).unwrap();
    fs::write(f.root.join("one.html"), "board").unwrap();
    files::mkdir(&f.ctx.pacer_home).unwrap();
    fs::write(f.ctx.pacer_home.join("strategy.yaml"),"planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nplugins:\n  installed:\n    fx-good: {version: 1.0.0, capabilities: [], canvasChecks: [design]}\n    fx-hang: {version: 1.0.0, capabilities: [], canvasChecks: [design]}\n").unwrap();
    for plugin in ["fx-good", "fx-hang"] {
        let dir = f.ctx.pacer_home.join("plugins").join(plugin);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pacer-plugin.json"),json!({"id":plugin,"version":"1.0.0","publisher":"fixture","host":">=1.13.0","entry":"run.sh","capabilities":[],"contributes":{"canvasCheck":{"kind":{"id":"design","title":"Design"}}}}).to_string()).unwrap();
        let script = r#"#!/bin/sh
while IFS= read -r line; do
 id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
 case "$line" in
 *'"method":"plugin.hello"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"%s","version":"1.0.0","protocol":"%s","contributes":[]}}\n' "$id" "$PACER_PLUGIN_ID" "$PACER_PLUGIN_PROTOCOL";;
 *'"method":"canvas.check"'*) [ "$PACER_PLUGIN_ID" = fx-hang ] && continue
 printf '{"jsonrpc":"2.0","id":%s,"result":{"findings":[{"rule":"contrast","message":"too dim","severity":"block"}]}}\n' "$id";;
 esac
done
"#;
        fs::write(dir.join("run.sh"), script).unwrap();
        fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let state = f.open().await;
    let host = pacer_plugin_registry::Host::serving(pacer_plugin_registry::HostConfig::from_ctx(
        &f.ctx, None, true,
    ));
    check::bind(&f.ctx, &host);
    let result = check::run(&f.ctx, id(&state), "base", "one").await;
    host.shutdown().await;
    let result = result.unwrap();
    assert!(
        result
            .iter()
            .any(|v| v["plugin"] == "fx-good" && v["rule"] == "contrast"),
        "{result:?}"
    );
    assert_eq!(
        result
            .iter()
            .filter(|v| v["plugin"] == "fx-hang" && v["severity"] == "info")
            .count(),
        1
    );
    i.as_object_mut().unwrap().remove("kind");
    files::write_index(&f.root, &i).unwrap();
    assert_eq!(check::checkers(&f.ctx, id(&state)).unwrap().len(), 2);
}

#[tokio::test]
async fn finding_sets_are_atomic_current_only_and_overrides_end_with_shared_content() {
    let f = Fixture::new();
    f.index("ready");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let s = f.open().await;
    let pid = id(&s);
    let hash = files::hash(b"first");
    let key = report::content_key(&f.ctx, pid, "base", &f.root, "one.html", &hash).unwrap();
    let found = findings::with_ids(
        pid,
        "base",
        "one",
        &hash,
        vec![json!({"plugin":"fx","rule":"r","severity":"block","message":"fix"})],
    );
    assert!(
        findings::replace(
            &f.ctx,
            pid,
            "base",
            "one",
            (&key, "signature", &hash),
            &found
        )
        .unwrap()
    );
    assert!(
        !findings::replace(
            &f.ctx,
            pid,
            "base",
            "one",
            (&key, "signature", &hash),
            &found
        )
        .unwrap()
    );
    let state = scan::state(&f.ctx, pid).unwrap();
    assert_eq!(state["boards"][0]["status"], "draft");
    findings::override_content(&f.ctx, pid, "base", "one", &key).unwrap();
    assert_eq!(
        scan::state(&f.ctx, pid).unwrap()["boards"][0]["status"],
        "ready"
    );
    fs::create_dir(f.root.join("system")).unwrap();
    fs::write(f.root.join("system/style.css"), "body{}").unwrap();
    assert_eq!(
        scan::state(&f.ctx, pid).unwrap()["boards"][0]["status"],
        "draft"
    );
    fs::write(f.root.join("one.html"), "second").unwrap();
    let state = scan::state(&f.ctx, pid).unwrap();
    assert!(
        check::list(&f.ctx, pid, &state, &json!({}))
            .unwrap()
            .is_empty()
    );
    findings::forget(&store::db(&f.ctx).unwrap(), pid, Some("one"), Some("base")).unwrap();
    assert!(
        findings::stored(&store::db(&f.ctx).unwrap(), pid)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn check_schedule_debounces_bounds_continuous_edits_and_polls_with_injected_time() {
    let mut t = check::Timing::default();
    assert!(t.due(0.0));
    t.poke(1.0);
    assert!(!t.due(1.3));
    t.poke(1.3);
    assert!(!t.due(1.6));
    assert!(t.due(1.71));
    t.poke(2.0);
    for n in 21..50 {
        let now = f64::from(n) / 10.0;
        t.poke(now);
        assert!(!t.due(now));
    }
    assert!(t.due(5.0));
    assert!(!t.due(9.9));
    assert!(t.due(10.0));
}

#[test]
fn report_upload_schema_enforces_nullables_bounds_finite_numbers_and_strict_keys() {
    assert!(report::validate_upload(br#"{"v":1,"truncated":false,"elements":[]}"#).is_ok());
    for body in [
        br#"{"v":2,"truncated":false,"elements":[]}"#.as_slice(),
        br#"{"v":1,"truncated":false,"elements":[],"extra":1}"#,
        br#"{"v":1,"truncated":false,"elements":[{}]}"#,
    ] {
        assert!(report::validate_upload(body).is_err());
    }
    assert_eq!(
        report::validate_upload(&vec![0; report::MAX_BYTES + 1])
            .unwrap_err()
            .code,
        Code::TooLarge
    );
}
#[tokio::test]
async fn report_without_page_is_unavailable_no_renderer() {
    let f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "content").unwrap();
    let s = f.open().await;
    let error = ops::board_report(&f.ctx, json!({"id":id(&s),"board":"one"}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert_eq!(error.data.unwrap()["reason"], "no_renderer");
}

#[test]
fn report_number_literal_matches_javascript_and_shared_asset_links_are_not_walked() {
    assert!(report::validate_upload(br#"{"v":1.0,"truncated":false,"elements":[]}"#).is_ok());
    let f = Fixture::new();
    f.index("draft");
    let db = store::db(&f.ctx).unwrap();
    let id = project::open(&f.ctx, &db, &f.root, None).unwrap();
    fs::create_dir(f.root.join("system")).unwrap();
    let outside = f._dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("style.css"), "one").unwrap();
    symlink(&outside, f.root.join("system/linked")).unwrap();
    let first = report::content_key(&f.ctx, &id, "base", &f.root, "one.html", "hash").unwrap();
    fs::write(outside.join("style.css"), "changed").unwrap();
    assert_eq!(
        report::content_key(&f.ctx, &id, "base", &f.root, "one.html", "hash").unwrap(),
        first
    );
}

#[tokio::test]
async fn close_and_base_board_remove_forget_only_their_cached_reports() {
    let mut f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "board").unwrap();
    let s = f.open().await;
    let dir = f.ctx.pacer_home.join("canvas/reports").join(id(&s));
    files::atomic(&dir.join("one/report.json"), b"{}").unwrap();
    files::atomic(&dir.join("other/report.json"), b"{}").unwrap();
    ops::board_remove(
        &f.ctx,
        json!({"id":id(&s),"board":"one","expect_rev":rev(&s)}),
    )
    .await
    .unwrap();
    assert!(!dir.join("one").exists());
    assert!(dir.join("other/report.json").exists());
    ops::project_close(&f.ctx, json!({"id":id(&s)}))
        .await
        .unwrap();
    assert!(!dir.exists());
    f.ctx
        .env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    let s = f.open().await;
    let db = store::db(&f.ctx).unwrap();
    db.execute(
        "INSERT INTO canvas_check_kinds(project_id,kind) VALUES(?,?)",
        rusqlite::params![id(&s), "old-kind"],
    )
    .unwrap();
    db.execute("INSERT INTO canvas_checks(project_id,view,board,key,signature,hash,at) VALUES(?,'base','one','key','sig','hash',1)",[id(&s)]).unwrap();
    ops::project_set(&f.ctx, json!({"id":id(&s),"forget_check_kinds":true}))
        .await
        .unwrap();
    assert!(
        findings::record(&db, id(&s), "base", "one")
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn new_canvas_reads_authorize_executor_before_scanning_project_files() {
    let mut f = Fixture::new();
    f.index("draft");
    fs::write(f.root.join("one.html"), "first").unwrap();
    let s = f.open().await;
    fs::write(f.root.join("one.html"), "must not be scanned").unwrap();
    let secret = files::hash(b"must not be scanned");
    f.ctx.env.insert("PACER_ROLE".into(), "executor".into());
    for op in [ops::finding_list, ops::check_run, ops::board_report] {
        assert_eq!(
            op(&f.ctx, json!({"id":id(&s),"board":"one"}))
                .await
                .unwrap_err()
                .code,
            Code::NotAllowed
        );
        assert!(store::blob(&f.ctx, &secret).is_none());
    }
}

#[test]
fn only_exact_owner_error_form_holds_a_checker_as_failing() {
    for message in [
        "plugin fx-good is failing: repeated crashes",
        "plugin fx-good is failing: bad hello",
    ] {
        assert!(check::owner_holds_failing(&err(
            Code::PluginUnavailable,
            message
        )));
        assert!(!check::owner_holds_failing(&err(
            Code::PluginTimeout,
            message
        )));
    }
    for message in [
        "plugin fx-good: the contrast check is failing",
        "plugin fx-good: plugin fx-good is failing: plugin-authored text",
        "prefix plugin fx-good is failing: crashes",
        "plugin fx-good is failing:missing space",
        "plugin fx good is failing: crashes",
    ] {
        assert!(
            !check::owner_holds_failing(&err(Code::PluginUnavailable, message)),
            "{message}"
        );
    }
}
