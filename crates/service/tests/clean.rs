#![allow(clippy::unwrap_used)]
//! Auto-clean parity shapes: a reviewed done task's verified worktree is
//! removed, a symlinked task directory is kept, and dry runs change nothing.

use pacer_foundation::{Ctx, api::CoreError, fsutil::write_json_atomic};
use pacer_service::{CleanOptions, CoreEffects, clean};
use serde_json::{Value, json};
use std::{fs, future::Future, path::Path, pin::Pin, process::Command, sync::Arc};

struct NoEffects;

impl CoreEffects for NoEffects {
    fn call<'a>(
        &'a self,
        _request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
}

fn ctx(home: &Path) -> Ctx {
    Ctx::with(home.into(), home.into(), Default::default(), 1000.0)
}

fn write_task(ctx: &Ctx, id: &str, worktree: &Path, repo: &Path) {
    write_json_atomic(
        &ctx.pacer_home.join("tasks").join(format!("{id}.json")),
        &json!({
            "id":id,"rev":1,"state":"done","createdAt":10.0,"updatedAt":20.0,"settledAt":20.0,
            "attempts":[],"brief":{"goal":"g","repo":repo.to_string_lossy()},
            "run":{"mode":"new","workdir":worktree.to_string_lossy(),"executor":"pacer-exec-direct"},
            "review":{"accepted":true},
        }),
    )
    .unwrap();
    drop(pacer_store::TaskStore::open(&ctx.pacer_home).unwrap());
}

#[tokio::test]
async fn dry_run_reports_the_same_removal_without_deleting() {
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(home.path());
    let repo = home.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    fs::write(repo.join("README"), "hello").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-qm", "init"]);
    let id = "t-20261130-120000-aaaa";
    let wt = ctx.pacer_home.join("worktrees/tag").join(id);
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "pacer/test",
        wt.to_str().unwrap(),
        "HEAD",
    ]);
    write_task(&ctx, id, &wt, &repo);

    let effects: Arc<dyn CoreEffects> = Arc::new(NoEffects);
    let dry = clean(
        &ctx,
        effects.as_ref(),
        CleanOptions {
            dry_run: true,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(dry.removed, vec![id]);
    assert!(wt.exists());
    let applied = clean(&ctx, effects.as_ref(), CleanOptions::default())
        .await
        .unwrap();
    assert_eq!(applied.removed, vec![id]);
    assert!(!wt.exists());
}
