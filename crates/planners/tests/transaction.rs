#![allow(clippy::expect_used, clippy::unwrap_used, clippy::result_large_err)]
//! S2.9: actual adapters through the admitted operation boundary, using only fixture homes.
use pacer_agent_connect::ops::NativeEffects;
#[cfg(feature = "test-seams")]
use pacer_agent_connect::ops::engine;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_install::agent_ops::agent_call;
use pacer_planners::registry;
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path, sync::Arc};

const ORIGINAL: &str = "{\n  \"theme\": \"dark\", \"userKey\": [1, 2]\n}\n";

fn context(home: &Path) -> Ctx {
    Ctx::with(
        home.into(),
        home.join("pacer"),
        HashMap::from([
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), home.join("bin").display().to_string()),
            (
                "PACER_BIN".into(),
                home.join("bin/pacer").display().to_string(),
            ),
            ("PACER_LOGIN_ENV".into(), "off".into()),
        ]),
        1_800_000_000.0,
    )
}

fn seed(home: &Path) {
    for dir in [
        "pacer",
        "bin",
        ".claude",
        ".codex",
        ".cursor",
        ".config/opencode",
    ] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    fs::write(home.join(".claude/settings.json"), ORIGINAL).unwrap();
}

fn call(ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
    let mut effects = NativeEffects {
        ctx: ctx.clone(),
        registry: Arc::new(registry()),
    };
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(agent_call(ctx, op, params, &mut effects))
}

fn preview(ctx: &Ctx) -> Value {
    call(ctx, "agent.preview", json!({"agent": "claude-code"})).unwrap()
}

fn connect(ctx: &Ctx, revision: &Value) -> Result<Value, CoreError> {
    call(
        ctx,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": revision}),
    )
}

#[test]
fn actual_claude_connect_and_undo_restore_exact_bytes() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let ctx = context(dir.path());
    let done = connect(&ctx, &preview(&ctx)["revision"]).unwrap();
    let settings = dir.path().join(".claude/settings.json");
    let value: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(value["userKey"], json!([1, 2]));
    assert_eq!(value["theme"], "dark");
    assert!(value["hooks"].is_object());
    call(&ctx, "agent.undo", json!({"agent": "claude-code", "consent": true, "preview_revision": done["undo"]["revision"]})).unwrap();
    assert_eq!(fs::read_to_string(settings).unwrap(), ORIGINAL);
    assert!(!dir.path().join(".claude/skills/pacer/SKILL.md").exists());
}

#[test]
fn intervening_settings_and_skill_edits_follow_typescript_preview_categories() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let ctx = context(dir.path());
    connect(&ctx, &preview(&ctx)["revision"]).unwrap();
    // Both edits change the preview representation: settings unchanged -> restore, skill
    // unchanged -> kept. TypeScript rejects the old revision and preserves both bytes.
    for rel in [".claude/settings.json", ".claude/skills/pacer/SKILL.md"] {
        let before = preview(&ctx);
        let path = dir.path().join(rel);
        let edited = format!("{}\n ", fs::read_to_string(&path).unwrap());
        fs::write(&path, &edited).unwrap();
        let manifest = fs::read(ctx.pacer_home.join("install-manifest.json")).unwrap();
        assert_eq!(
            connect(&ctx, &before["revision"]).unwrap_err().code,
            Code::Conflict
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        assert_eq!(
            fs::read(ctx.pacer_home.join("install-manifest.json")).unwrap(),
            manifest
        );
        let fresh = preview(&ctx);
        assert_ne!(fresh["revision"], before["revision"]);
        connect(&ctx, &fresh["revision"]).unwrap();
        // The reserved pacer skill is refreshed by explicit edit, as in TypeScript;
        // plugin-owned skills use create_if_absent and preserve edits (units.rs).
        if rel.ends_with("SKILL.md") {
            assert_ne!(fs::read_to_string(path).unwrap(), edited);
        }
    }
}

#[test]
fn edits_within_the_same_preview_category_are_merged_as_in_typescript() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let ctx = context(dir.path());
    let before = preview(&ctx);
    fs::write(
        dir.path().join(".claude/settings.json"),
        "{\"theme\":\"light\"}\n",
    )
    .unwrap();
    assert_eq!(before["revision"], preview(&ctx)["revision"]);
    connect(&ctx, &before["revision"]).unwrap();
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["theme"], "light");
}

// A separate test process makes exit(137) a real crash, not a fabricated journal.
#[test]
#[cfg(feature = "test-seams")]
fn crash_child() {
    let Ok(home) = std::env::var("PACER_S29_CHILD_HOME") else {
        return;
    };
    let ctx = context(Path::new(&home));
    let result = connect(&ctx, &preview(&ctx)["revision"]);
    if std::env::var_os("PACER_S29_EXPECT_CONFLICT").is_some() {
        assert_eq!(result.unwrap_err().code, Code::Conflict);
    } else {
        result.unwrap();
    }
}

#[test]
#[cfg(feature = "test-seams")]
fn crashed_connect_recovers_or_preserves_a_conflicting_user_edit() {
    use std::process::Command;
    for conflict in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_child", "--nocapture"])
            .env_clear()
            .env("HOME", dir.path())
            .env("PACER_HOME", dir.path().join("pacer"))
            .env("PACER_LOGIN_ENV", "off")
            .env("PACER_S29_CHILD_HOME", dir.path())
            .env("PACER_TEST_CRASH_AFTER_WRITES", "1")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(137));
        let ctx = context(dir.path());
        let journal = ctx.pacer_home.join("install-transaction.json");
        let skill = dir.path().join(".claude/skills/pacer/SKILL.md");
        assert!(journal.exists() && skill.exists());
        if conflict {
            fs::write(&skill, "user edit").unwrap();
            assert_eq!(
                connect(&ctx, &json!("stale")).unwrap_err().code,
                Code::Conflict
            );
            assert_eq!(fs::read_to_string(&skill).unwrap(), "user edit");
            assert!(journal.exists());
            fs::remove_file(&skill).unwrap();
        }
        engine(&ctx, &registry())
            .unwrap()
            .startup(ctx.now as i64)
            .unwrap();
        assert!(!journal.exists() && !skill.exists());
        assert_eq!(
            fs::read_to_string(dir.path().join(".claude/settings.json")).unwrap(),
            ORIGINAL
        );
        connect(&ctx, &preview(&ctx)["revision"]).unwrap();
        assert!(!journal.exists());
        assert!(ctx.pacer_home.join("install-manifest.json").exists());
    }
}

#[path = "support/filesystem.rs"]
mod filesystem;

#[test]
fn filesystem_guard_child() {
    let Ok(home) = std::env::var("PACER_S29_GUARD_HOME") else {
        return;
    };
    let home = Path::new(&home);
    // A pre-existing readable sibling and a new sibling are the negative controls. The
    // unguarded parent proved access first; neither contents nor a write may cross the guard.
    let outside = std::env::var("PACER_S29_OUTSIDE").unwrap();
    assert!(
        fs::read_to_string(&outside).is_err(),
        "guard allowed an outside read"
    );
    assert!(
        fs::write(format!("{outside}.write"), "escape").is_err(),
        "guard allowed an outside write"
    );
    seed(home);
    let ctx = context(home);
    let rows = pacer_planners::detect::detect_agents(&ctx, None);
    let codex = rows.iter().find(|row| row["agent"] == "codex").unwrap();
    assert_eq!(codex["found"], false);
    assert_eq!(codex["install_hint"], "npm install -g @openai/codex");
    assert_eq!(
        fs::read_dir(ctx.pacer_home.join("cache")).unwrap().count(),
        1
    );
    assert_eq!(fs::read_dir(home.join(".codex")).unwrap().count(), 0);
    assert_eq!(
        fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        ORIGINAL
    );
    let done = connect(&ctx, &preview(&ctx)["revision"]).unwrap();
    call(&ctx, "agent.undo", json!({"agent": "claude-code", "consent": true, "preview_revision": done["undo"]["revision"]})).unwrap();
    assert_eq!(
        fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        ORIGINAL
    );
}

#[test]
fn filesystem_boundary_has_negative_read_and_write_controls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    let outside = root.join("outside");
    fs::write(&outside, "readable outside guard").unwrap();
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "readable outside guard"
    );
    let output = filesystem::child(&home, &std::env::current_exe().unwrap())
        .env("PACER_S29_OUTSIDE", &outside)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "guarded scenario: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "readable outside guard"
    );
    assert!(!root.join("outside.write").exists());
}

#[test]
#[cfg(feature = "test-seams")]
fn a_crash_after_manifest_commit_only_removes_the_journal_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child"])
        .env_clear()
        .env("HOME", dir.path())
        .env("PACER_HOME", dir.path().join("pacer"))
        .env("PACER_LOGIN_ENV", "off")
        .env("PACER_S29_CHILD_HOME", dir.path())
        .env("PACER_TEST_CRASH_AFTER_MANIFEST", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(137));
    let ctx = context(dir.path());
    let manifest = fs::read(ctx.pacer_home.join("install-manifest.json")).unwrap();
    let settings = fs::read(dir.path().join(".claude/settings.json")).unwrap();
    assert!(ctx.pacer_home.join("install-transaction.json").exists());
    engine(&ctx, &registry())
        .unwrap()
        .startup(ctx.now as i64)
        .unwrap();
    assert!(!ctx.pacer_home.join("install-transaction.json").exists());
    assert_eq!(
        fs::read(ctx.pacer_home.join("install-manifest.json")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read(dir.path().join(".claude/settings.json")).unwrap(),
        settings
    );
}

#[test]
#[cfg(feature = "test-seams")]
fn a_user_edit_during_apply_is_never_clobbered_by_apply_or_recovery() {
    use std::process::{Child, Command};
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let ctx = context(dir.path());
    let mut child = OwnedChild(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_child"])
            .env_clear()
            .env("HOME", dir.path())
            .env("PACER_HOME", &ctx.pacer_home)
            .env("PACER_LOGIN_ENV", "off")
            .env("PACER_S29_CHILD_HOME", dir.path())
            .env("PACER_S29_EXPECT_CONFLICT", "1")
            .env("PACER_TEST_INSTALL_PAUSE_AFTER_WRITES", "1")
            .spawn()
            .unwrap(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !ctx.pacer_home.join("install-test-paused").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "child did not reach apply seam"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let journal = ctx.pacer_home.join("install-transaction.json");
    let pending: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let next = pending["files"][1]["path"].as_str().unwrap();
    fs::create_dir_all(Path::new(next).parent().unwrap()).unwrap();
    fs::write(next, "user edit during apply").unwrap();
    fs::write(ctx.pacer_home.join("install-test-resume"), "resume").unwrap();
    assert!(child.0.wait().unwrap().success());
    assert_eq!(fs::read_to_string(next).unwrap(), "user edit during apply");
    assert!(journal.exists(), "conflicting recovery leaves evidence");
    assert!(!ctx.pacer_home.join("install-manifest.json").exists());
}
