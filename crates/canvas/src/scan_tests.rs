#![allow(clippy::unwrap_used)]
use super::*;
use rusqlite::params;

fn view(name: &str, root: &str) -> Value {
    json!({"view":name,"root":root,"state":"ok","taskId":null,"indexError":null})
}
fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1.0,
    );
    let db = store::db(&ctx).unwrap();
    sync_views(
        &db,
        "p",
        &[view("base", "old"), view("gone", "gone")],
        || {},
    )
    .unwrap();
    (dir, ctx, db)
}
fn rows(db: &Connection) -> Vec<(String, String)> {
    db.prepare("SELECT view,root FROM canvas_views WHERE project_id='p' ORDER BY view")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}
#[test]
fn view_diff_is_atomic_and_keeps_unchanged_rows() {
    let (_dir, ctx, db) = fixture();
    // Even attempting an upsert of the unchanged base row fails the test.
    db.execute_batch("CREATE TRIGGER keep_base_insert BEFORE INSERT ON canvas_views WHEN NEW.view='base' BEGIN SELECT RAISE(FAIL,'unchanged insert'); END;
        CREATE TRIGGER keep_base_delete BEFORE DELETE ON canvas_views WHEN OLD.view='base' BEGIN SELECT RAISE(FAIL,'unchanged delete'); END;
        CREATE TRIGGER keep_base_update BEFORE UPDATE ON canvas_views WHEN OLD.view='base' BEGIN SELECT RAISE(FAIL,'unchanged update'); END;").unwrap();
    let reader = store::db(&ctx).unwrap();
    let old = rows(&reader);
    sync_views(&db, "p", &[view("base", "old"), view("new", "new")], || {
        assert!(!db.is_autocommit());
        assert_eq!(rows(&reader), old, "uncommitted removal must be invisible");
    })
    .unwrap();
    assert_eq!(
        rows(&reader),
        vec![("base".into(), "old".into()), ("new".into(), "new".into())]
    );
    sync_views(
        &db,
        "p",
        &[view("base", "old"), view("new", "changed")],
        || {
            assert_eq!(rows(&reader)[1].1, "new");
        },
    )
    .unwrap();
    assert_eq!(rows(&reader)[1].1, "changed");
}
#[test]
fn failed_view_diff_rolls_back_removals_and_updates() {
    let (_dir, ctx, db) = fixture();
    let reader = store::db(&ctx).unwrap();
    let old = rows(&reader);
    db.execute_batch("CREATE TRIGGER fail_new BEFORE INSERT ON canvas_views WHEN NEW.view='new' BEGIN SELECT RAISE(FAIL,'fixture insert failure'); END;").unwrap();
    assert!(
        sync_views(
            &db,
            "p",
            &[view("base", "changed"), view("new", "new")],
            || {}
        )
        .is_err()
    );
    assert!(db.is_autocommit());
    assert_eq!(rows(&reader), old);
}
#[test]
fn immediate_view_transaction_excludes_other_writers() {
    let (_dir, ctx, db) = fixture();
    let writer = store::db(&ctx).unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    sync_views(
        &db,
        "p",
        &[view("base", "old"), view("gone", "gone")],
        || {
            let err = writer
                .execute(
                    "UPDATE canvas_views SET root=? WHERE project_id=?",
                    params!["other", "p"],
                )
                .unwrap_err();
            assert_eq!(
                err.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
        },
    )
    .unwrap();
}
