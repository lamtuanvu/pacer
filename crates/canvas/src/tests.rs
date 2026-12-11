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
    let short = tempfile::tempdir_in("/tmp").unwrap();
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
