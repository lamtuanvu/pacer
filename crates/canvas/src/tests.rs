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
