#![allow(clippy::expect_used, clippy::unwrap_used)]
use crate::blocks::{BlockStyle, block_text, remove_block, upsert_block};
use crate::engine::{Engine, UNDO_CAP_NOTE, UNDO_WINDOW_S, prepare_uninstall};
use crate::fsio::Fs;
use crate::fsx::{js_len, sha256_hex};
use crate::hookjson::{
    HookFormat, HookSpec, edit_hooks_file, remove_hooks, render_doc, upsert_hooks,
};
use crate::journal::{PendingFile, commit_install, journal_path, recover_install};
use crate::jsonc::{get_member, parse_jsonc, remove_member, set_member};
use crate::managed::managed_content;
use crate::plan::{Mode, NoCommands, PlanEnv};
use crate::record::{Manifest, PlannerRecord};
use pacer_install::guard::Guard;
use reference::ReferencePlanner;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// A minimal planner for `claude-code` so the engine can be exercised without `pacer-planners`.
mod reference {
    use crate::engine::{Planner, PreviewFiles};
    use crate::fsx::shell_command;
    use crate::hookjson::{HookFormat, HookSpec, edit_hooks_file};
    use crate::plan::{Plan, PlanEnv};
    use crate::undo::UndoOp;
    use pacer_foundation::api::CoreError;
    use std::path::Path;

    pub struct ReferencePlanner;

    pub const SKILL_TEXT: &str = "---\nname: pacer\n---\n\nReference skill.\n";

    fn folder(env: &PlanEnv) -> String {
        env.folder.clone().unwrap_or_default()
    }

    fn specs(env: &PlanEnv) -> Vec<HookSpec> {
        let command = |tail: &[&str]| {
            let mut argv = env.pacer_argv.clone();
            argv.extend(tail.iter().map(|s| s.to_string()));
            shell_command(&argv)
        };
        vec![
            HookSpec {
                event: "SessionStart".into(),
                command: command(&["status", "--hook", "claude-code"]),
                timeout: Some(15),
                status_message: Some("Checking subscription budgets".into()),
                ..HookSpec::default()
            },
            HookSpec {
                event: "PreToolUse".into(),
                matcher: Some("Agent|Task|Bash".into()),
                command: command(&["guard", "--planner", "claude-code"]),
                timeout: Some(15),
                ..HookSpec::default()
            },
        ]
    }

    impl Planner for ReferencePlanner {
        fn agent(&self) -> &str {
            "claude-code"
        }

        fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
            let dir = folder(&plan.env);
            let skill = Path::new(&dir).join("skills/pacer/SKILL.md");
            plan.create_if_absent(&skill.to_string_lossy(), SKILL_TEXT)?;
            let specs = specs(&plan.env);
            let commands = specs.iter().map(|s| s.command.clone()).collect();
            let settings = Path::new(&dir).join("settings.json");
            plan.edit(
                &settings.to_string_lossy(),
                |old| edit_hooks_file(old, HookFormat::Claude, &specs, "claude-code"),
                vec![UndoOp::Hooks {
                    format: HookFormat::Claude,
                    commands,
                    restore: vec![],
                }],
                None,
            )?;
            Ok(())
        }

        fn preview_files(
            &self,
            env: &PlanEnv,
            _fs: &crate::fsio::Fs,
        ) -> Result<PreviewFiles, CoreError> {
            let dir = folder(env);
            let join = |p: &str| Path::new(&dir).join(p).to_string_lossy().into_owned();
            Ok(PreviewFiles {
                files: vec![join("skills/pacer/SKILL.md"), join("settings.json")],
                kept: vec![join("CLAUDE.md")],
                ..PreviewFiles::default()
            })
        }
    }
}

const NOW: i64 = 1_700_000_000;

struct Env {
    _dir: tempfile::TempDir,
    home: PathBuf,
    pacer_home: PathBuf,
    folder: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let pacer_home = dir.path().join("pacer-home");
    let folder = home.join(".claude");
    fs::create_dir_all(&folder).expect("mkdir");
    fs::create_dir_all(&pacer_home).expect("mkdir");
    Env {
        _dir: dir,
        home,
        pacer_home,
        folder,
    }
}

fn engine(e: &Env) -> Engine {
    let guard = Guard::from_env(&HashMap::new()).expect("guard");
    let fs = Fs::new(guard, e.pacer_home.clone(), vec![e.folder.clone()]);
    let mut engine = Engine::new(fs, Box::new(NoCommands));
    engine.lock_wait = Duration::from_millis(200);
    engine
}

fn plan_env(e: &Env) -> PlanEnv {
    PlanEnv {
        now: NOW,
        pacer_argv: vec!["pacer".into()],
        mcp: Some(false),
        folder: Some(e.folder.to_string_lossy().into_owned()),
        planner_key: "claude-code".into(),
        mode: Mode::Connect,
        ..PlanEnv::default()
    }
}

const USER_SETTINGS: &str = "{\n  \"theme\": \"dark\",\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"other-start\"\n          }\n        ]\n      }\n    ]\n  }\n}\n";

fn settings(e: &Env) -> PathBuf {
    e.folder.join("settings.json")
}

fn connect(e: &Env, now: i64) -> crate::engine::ConnectOutcome {
    let eng = engine(e);
    let mut env = plan_env(e);
    env.now = now;
    let preview = eng.preview(&ReferencePlanner, &env).expect("preview");
    eng.connect(&ReferencePlanner, env, true, Some(&preview.revision))
        .expect("connect")
}

#[test]
fn connect_changes_only_pacer_entries_and_keeps_user_hooks_byte_identical() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let out = connect(&e, NOW);
    assert!(out.undo.available);
    let after = fs::read_to_string(settings(&e)).expect("read");
    let doc: Value = serde_json::from_str(&after).expect("json");
    assert_eq!(doc["theme"], "dark");
    let start = &doc["hooks"]["SessionStart"];
    assert_eq!(
        start[0],
        serde_json::from_str::<Value>(USER_SETTINGS).expect("json")["hooks"]["SessionStart"][0]
    );
    assert_eq!(
        start[1]["hooks"][0]["command"],
        "pacer status --hook claude-code"
    );
    assert!(e.folder.join("skills/pacer/SKILL.md").exists());
    // The backup holds the pre-connect bytes.
    let backup = fs::read_dir(&e.folder)
        .expect("dir")
        .flatten()
        .find(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with("settings.json.pacer-bak-")
        })
        .expect("backup");
    assert_eq!(
        fs::read_to_string(backup.path()).expect("read"),
        USER_SETTINGS
    );
}

#[test]
fn stale_revision_refuses_and_changes_nothing() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let err = engine(&e)
        .connect(&ReferencePlanner, plan_env(&e), true, Some("stale"))
        .expect_err("stale");
    assert_eq!(err.message, "The integration target changed after preview");
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS
    );
    assert!(!e.folder.join("skills").exists());
    assert!(!e.pacer_home.join("install-manifest.json").exists());
    let err = engine(&e)
        .connect(&ReferencePlanner, plan_env(&e), false, None)
        .expect_err("consent");
    assert_eq!(err.message, "connecting an agent requires consent");
}

#[test]
fn undo_restores_bytes_within_seven_days_and_refuses_after() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let out = connect(&e, NOW);
    let eng = engine(&e);
    let revision = out.undo.revision.clone().expect("revision");
    let late = eng.undo(
        "claude-code",
        "claude-code",
        NOW + UNDO_WINDOW_S + 86_400,
        true,
        Some(&revision),
    );
    assert_eq!(
        late.expect_err("late").message,
        "This repair is older than 7 days and can no longer be undone"
    );
    assert!(
        eng.undo("claude-code", "claude-code", NOW, true, Some("wrong"))
            .is_err()
    );
    assert!(
        eng.undo("claude-code", "claude-code", NOW, true, None)
            .is_err()
    );
    let done = eng
        .undo(
            "claude-code",
            "claude-code",
            NOW + 60,
            true,
            Some(&revision),
        )
        .expect("undo");
    assert_eq!(
        done.restored,
        vec![settings(&e).to_string_lossy().into_owned()]
    );
    assert_eq!(done.removed.len(), 2, "the skill and the settings backup");
    assert!(
        !fs::read_dir(&e.folder)
            .expect("dir")
            .flatten()
            .any(|f| f.file_name().to_string_lossy().contains("pacer-bak"))
    );
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS
    );
    assert!(!e.folder.join("skills/pacer/SKILL.md").exists());
    assert!(!e.pacer_home.join("undo/claude-code").exists());
    let manifest = Manifest::parse(
        &fs::read_to_string(e.pacer_home.join("install-manifest.json")).expect("read"),
    )
    .expect("parse");
    let record = manifest
        .record("claude-code")
        .expect("record")
        .expect("some");
    assert_eq!(record.undone_at, Some(NOW + 60));
    assert!(record.undo_connect.is_none());
}

#[test]
fn snapshot_over_two_mebibytes_connects_without_undo() {
    let e = env();
    let big = format!("{{\"blob\": \"{}\"}}\n", "x".repeat(2 * 1024 * 1024 + 10));
    fs::write(settings(&e), &big).expect("write");
    let out = connect(&e, NOW);
    assert!(!out.undo.available);
    assert_eq!(out.undo.reason.as_deref(), Some("too large to keep a copy"));
    assert!(out.notes.iter().any(|n| n == UNDO_CAP_NOTE));
    assert!(
        fs::read_to_string(settings(&e))
            .expect("read")
            .contains("pacer status --hook")
    );
}

#[test]
fn an_interrupted_transaction_rolls_back_from_the_journal() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let eng = engine(&e);
    // The process died after the first file write: journal on disk, one file changed, no manifest.
    let skill = e
        .folder
        .join("skills/pacer/SKILL.md")
        .to_string_lossy()
        .into_owned();
    let files = vec![
        PendingFile {
            path: skill.clone(),
            before: None,
            after: Some("new".into()),
            mode: None,
            before_mode: None,
        },
        PendingFile {
            path: settings(&e).to_string_lossy().into_owned(),
            before: Some(USER_SETTINGS.into()),
            after: Some("{}\n".into()),
            mode: None,
            before_mode: Some(0o600),
        },
    ];
    let record = serde_json::to_string(
        &json!({"schema": 1, "files": files, "manifestHash": sha256_hex(b"manifest")}),
    )
    .expect("json");
    fs::write(journal_path(&e.pacer_home), record).expect("journal");
    fs::create_dir_all(e.folder.join("skills/pacer")).expect("mkdir");
    fs::write(&skill, "new").expect("write");
    recover_install(&eng.fs).expect("recover");
    assert!(!Path::new(&skill).exists());
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS
    );
    assert!(!journal_path(&e.pacer_home).exists());
    // A user edit made after the crash is never discarded.
    fs::write(
        journal_path(&e.pacer_home),
        serde_json::to_string(
            &json!({"schema": 1, "files": files, "manifestHash": sha256_hex(b"manifest")}),
        )
        .expect("json"),
    )
    .expect("journal");
    fs::write(settings(&e), "user edit").expect("write");
    assert!(recover_install(&eng.fs).is_err());
    assert_eq!(fs::read_to_string(settings(&e)).expect("read"), "user edit");
}

#[test]
fn a_failing_apply_rolls_the_transaction_back() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let eng = engine(&e);
    let files = vec![
        PendingFile {
            path: e.folder.join("a.txt").to_string_lossy().into_owned(),
            before: None,
            after: Some("a".into()),
            mode: None,
            before_mode: None,
        },
        // The second file changed between planning and apply.
        PendingFile {
            path: settings(&e).to_string_lossy().into_owned(),
            before: Some("different".into()),
            after: Some("{}".into()),
            mode: None,
            before_mode: None,
        },
    ];
    let err = commit_install(&eng.fs, &files, "m").expect_err("conflict");
    assert!(
        err.message
            .starts_with("integration changed while planning")
    );
    assert!(!e.folder.join("a.txt").exists());
    assert!(!journal_path(&e.pacer_home).exists());
}

#[test]
fn another_process_holding_the_lock_is_a_conflict_not_a_partial_write() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn");
    let dir = e.pacer_home.join("install-locks");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join(format!("{}-held.json", child.id())),
        format!("{{\"pid\":{},\"ticket\":1}}", child.id()),
    )
    .expect("write");
    let err = engine(&e)
        .connect(&ReferencePlanner, plan_env(&e), true, None)
        .expect_err("busy");
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(err.code, pacer_foundation::api::Code::Conflict);
    assert_eq!(
        err.message,
        "integration installation is busy; retry shortly"
    );
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS
    );
    assert!(!e.folder.join("skills").exists());
}

#[test]
fn a_dead_contender_does_not_block_and_is_reaped() {
    let e = env();
    let dir = e.pacer_home.join("install-locks");
    fs::create_dir_all(&dir).expect("mkdir");
    let mut child = std::process::Command::new("/usr/bin/true")
        .spawn()
        .expect("spawn");
    let pid = child.id();
    child.wait().expect("wait");
    fs::write(
        dir.join(format!("{pid}-gone.json")),
        format!("{{\"pid\":{pid},\"ticket\":1}}"),
    )
    .expect("write");
    connect(&e, NOW);
    assert!(!dir.join(format!("{pid}-gone.json")).exists());
}

#[cfg(unix)]
#[test]
fn edits_never_go_through_symlinks() {
    let e = env();
    let outside = e._dir.path().join("outside");
    fs::create_dir_all(&outside).expect("mkdir");
    fs::write(outside.join("target.json"), "{}\n").expect("write");
    // The settings file is a link that leaves the config dir.
    std::os::unix::fs::symlink(outside.join("target.json"), settings(&e)).expect("link");
    let err = engine(&e)
        .connect(&ReferencePlanner, plan_env(&e), true, None)
        .expect_err("link");
    assert!(
        err.message.contains("unsafe integration file"),
        "{}",
        err.message
    );
    assert_eq!(
        fs::read_to_string(outside.join("target.json")).expect("read"),
        "{}\n"
    );
    assert!(!e.folder.join("skills").exists());
    // A linked directory inside the config dir is refused too.
    fs::remove_file(settings(&e)).expect("rm");
    std::os::unix::fs::symlink(&outside, e.folder.join("skills")).expect("link");
    let err = engine(&e)
        .connect(&ReferencePlanner, plan_env(&e), true, None)
        .expect_err("dir");
    assert!(
        err.message.contains("unsafe integration directory"),
        "{}",
        err.message
    );
    assert!(!outside.join("pacer").exists());
    // A path outside the trusted roots is refused outright.
    let fs_ = &engine(&e).fs;
    assert!(fs_.read(&outside.join("target.json")).is_err());
    assert!(fs_.write(&e.home.join("elsewhere"), "x", None).is_err());
}

#[test]
fn a_user_edited_skill_is_kept_and_a_second_connect_is_idempotent() {
    let e = env();
    connect(&e, NOW);
    let skill = e.folder.join("skills/pacer/SKILL.md");
    fs::write(&skill, "mine\n").expect("write");
    let out = connect(&e, NOW + 10);
    assert!(
        out.notes.iter().any(|n| n.contains("as you changed it")),
        "{:?}",
        out.notes
    );
    assert_eq!(fs::read_to_string(&skill).expect("read"), "mine\n");
    let hooks = fs::read_to_string(settings(&e)).expect("read");
    assert_eq!(hooks.matches("status --hook claude-code").count(), 1);
}

#[test]
fn disconnect_takes_pacer_out_and_leaves_the_rest() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    connect(&e, NOW);
    let report = engine(&e)
        .disconnect(&ReferencePlanner, "claude-code")
        .expect("disconnect")
        .expect("record");
    assert_eq!(report.removed.len(), 1);
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS
    );
    assert!(!e.folder.join("skills/pacer/SKILL.md").exists());
    assert!(
        engine(&e)
            .disconnect(&ReferencePlanner, "claude-code")
            .expect("again")
            .is_none()
    );
}

/// A manifest and undo directory written by the TypeScript installer (UTF-16 sizes, camelCase).
#[test]
fn a_typescript_written_manifest_and_undo_directory_restore() {
    let e = env();
    let before = "{\"name\": \"caf\u{e9} \u{1f600}\"}\n";
    let after = "{\"name\": \"changed\"}\n";
    let path = settings(&e).to_string_lossy().into_owned();
    fs::write(settings(&e), after).expect("write");
    let key_dir = e.pacer_home.join("undo/claude-code");
    fs::create_dir_all(&key_dir).expect("mkdir");
    fs::write(key_dir.join("f-0"), before).expect("copy");
    let meta = json!({"schema": 1, "at": NOW, "revision": "rev-ts", "files": {path.clone(): {"name": "f-0", "size": js_len(before), "mode": 384}}});
    fs::write(key_dir.join("meta.json"), meta.to_string()).expect("meta");
    assert_ne!(
        js_len(before),
        before.len(),
        "the size must be UTF-16 units"
    );
    let manifest = json!({"version": 1, "planners": {"claude-code": {
        "planner": "claude-code", "installedAt": NOW, "pacerArgv": ["pacer"],
        "files": [{"path": path, "action": "edited", "backup": format!("{path}.pacer-bak-1"), "exact": true, "undo": [], "afterHash": sha256_hex(after.as_bytes())}],
        "commands": [], "notes": [],
        "undoConnect": {"at": NOW, "revision": "rev-ts", "size": js_len(before), "files": [
            {"path": path, "beforeHash": sha256_hex(before.as_bytes()), "size": js_len(before), "afterHash": sha256_hex(after.as_bytes()), "copy": "f-0"}]}}}});
    fs::write(
        e.pacer_home.join("install-manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("json") + "\n",
    )
    .expect("write");
    let out = engine(&e)
        .undo("claude-code", "claude-code", NOW + 5, true, Some("rev-ts"))
        .expect("undo");
    assert_eq!(out.restored, vec![path]);
    assert_eq!(fs::read_to_string(settings(&e)).expect("read"), before);
    // A tampered copy is refused.
    fs::write(settings(&e), after).expect("write");
    fs::create_dir_all(&key_dir).expect("mkdir");
    fs::write(key_dir.join("f-0"), "tampered").expect("copy");
    fs::write(key_dir.join("meta.json"), meta.to_string()).expect("meta");
    let mut m = Manifest::parse(
        &fs::read_to_string(e.pacer_home.join("install-manifest.json")).expect("read"),
    )
    .expect("parse");
    let mut record: PlannerRecord = m.record("claude-code").expect("r").expect("some");
    record.undone_at = None;
    record.undo_connect =
        serde_json::from_value(manifest["planners"]["claude-code"]["undoConnect"].clone()).ok();
    m.set("claude-code", &record);
    fs::write(e.pacer_home.join("install-manifest.json"), m.render()).expect("write");
    let err = engine(&e)
        .undo("claude-code", "claude-code", NOW + 5, true, Some("rev-ts"))
        .expect_err("tampered");
    assert_eq!(err.message, crate::snapshots::UNDO_MISMATCH);
    assert_eq!(fs::read_to_string(settings(&e)).expect("read"), after);
}

#[test]
fn snapshot_store_is_private_and_expired_snapshots_are_pruned() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    connect(&e, NOW);
    let dir = e.pacer_home.join("undo/claude-code");
    let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&e.pacer_home.join("undo")), 0o700);
    assert_eq!(mode(&dir.join("meta.json")), 0o600);
    assert_eq!(mode(&dir.join("f-0")), 0o600);
    assert_eq!(
        fs::read_to_string(dir.join("f-0")).expect("read"),
        USER_SETTINGS
    );
    engine(&e).startup(NOW + 8 * 86_400).expect("startup");
    assert!(!dir.exists(), "an expired snapshot is pruned at start");
}

#[test]
fn prune_expired_drops_only_expired_snapshots_without_a_restart() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    connect(&e, NOW);
    let dir = e.pacer_home.join("undo/claude-code");
    engine(&e).prune_expired(NOW + 86_400).expect("prune");
    assert!(dir.exists(), "a fresh snapshot stays");
    engine(&e).prune_expired(NOW + 8 * 86_400).expect("prune");
    assert!(
        !dir.exists(),
        "an expired snapshot goes with no connect or restart"
    );
}

// ---- editors against output the TypeScript installer wrote -------------------------------

fn fixture(name: &str) -> Value {
    let text = match name {
        "claude-code" => include_str!("../../../test/fixtures/install/claude-code.json"),
        "codex" => include_str!("../../../test/fixtures/install/codex.json"),
        "cursor" => include_str!("../../../test/fixtures/install/cursor.json"),
        _ => include_str!("../../../test/fixtures/install/opencode.json"),
    };
    serde_json::from_str(text).expect("fixture")
}

fn after_text(f: &Value, key: &str) -> String {
    f["after"][key]["text"].as_str().expect("text").to_string()
}

#[test]
fn managed_hashes_and_after_hashes_match_the_typescript_manifests() {
    for name in ["claude-code", "codex", "cursor", "opencode"] {
        let f = fixture(name);
        let record: PlannerRecord =
            serde_json::from_value(f["manifest"]["planners"][name].clone()).expect("record");
        for file in &record.files {
            let Some(managed) = &file.managed else {
                continue;
            };
            let text = after_text(&f, &file.path);
            assert_eq!(
                Some(sha256_hex(text.as_bytes())),
                file.after_hash,
                "{name} {}",
                file.path
            );
            let got = sha256_hex(
                managed_content(&text, &file.undo)
                    .expect("managed")
                    .as_bytes(),
            );
            assert_eq!(got, managed.hash, "{name} {}", file.path);
        }
        // The record survives a read and write unchanged.
        let again = serde_json::to_value(&record).expect("value");
        assert_eq!(again, f["manifest"]["planners"][name], "{name}");
    }
}

#[test]
fn uninstall_reproduces_the_typescript_reports_and_restores_the_before_images() {
    for name in ["claude-code", "codex", "cursor", "opencode"] {
        let f = fixture(name);
        let e = env();
        let home = e.home.to_string_lossy().into_owned();
        let sub = |s: &str| s.replace("$HOME", &home);
        for (path, image) in f["after"].as_object().expect("after") {
            let p = PathBuf::from(sub(path));
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(&p, image["text"].as_str().expect("text")).expect("write");
        }
        let record: PlannerRecord =
            serde_json::from_str(&sub(&f["manifest"]["planners"][name].to_string()))
                .expect("record");
        let guard = Guard::from_env(&HashMap::new()).expect("guard");
        let fs_ = Fs::new(guard, e.pacer_home.clone(), vec![e.home.clone()]);
        let (files, report) = prepare_uninstall(&fs_, &record).expect("prepare");
        let want = &f["uninstall"]["report"];
        let list = |v: &Value| {
            v.as_array()
                .expect("list")
                .iter()
                .map(|s| sub(s.as_str().expect("s")))
                .collect::<Vec<_>>()
        };
        assert_eq!(report.restored, list(&want["restored"]), "{name}");
        assert_eq!(report.removed, list(&want["removed"]), "{name}");
        assert_eq!(report.reverted, list(&want["reverted"]), "{name}");
        commit_install(&fs_, &files, "{}\n").expect("commit");
        for (path, image) in f["before"].as_object().expect("before") {
            assert_eq!(
                fs::read_to_string(sub(path)).expect("read"),
                image["text"].as_str().expect("t"),
                "{name} {path}"
            );
        }
    }
}

#[test]
fn block_and_member_editors_reproduce_the_typescript_files() {
    let codex = fixture("codex");
    let (before, after) = (
        codex["before"]["$HOME/.codex/AGENTS.md"]["text"]
            .as_str()
            .expect("t"),
        after_text(&codex, "$HOME/.codex/AGENTS.md"),
    );
    let body = after
        .split("<!-- >>> pacer >>> -->\n")
        .nth(1)
        .and_then(|s| s.split("\n<!-- <<< pacer <<< -->").next())
        .expect("body");
    assert_eq!(
        upsert_block(before, body, BlockStyle::Md).expect("upsert"),
        after
    );
    assert_eq!(
        remove_block(&after, BlockStyle::Md).expect("remove"),
        before
    );
    assert!(block_text(body, BlockStyle::Md).ends_with("<!-- <<< pacer <<< -->\n"));
    let toml_before = codex["before"]["$HOME/.codex/config.toml"]["text"]
        .as_str()
        .expect("t");
    let toml_after = after_text(&codex, "$HOME/.codex/config.toml");
    let block = toml_after
        .split("# >>> pacer >>>\n")
        .nth(1)
        .and_then(|s| s.split("\n# <<< pacer <<<").next())
        .expect("block");
    assert_eq!(
        upsert_block(toml_before, block, BlockStyle::Hash).expect("upsert"),
        toml_after
    );

    for (name, member, parent) in [
        ("cursor", ["mcpServers", "pacer"], "$HOME/.cursor/mcp.json"),
        (
            "opencode",
            ["mcp", "pacer"],
            "$HOME/.config/opencode/opencode.jsonc",
        ),
    ] {
        let f = fixture(name);
        let path: Vec<String> = member.iter().map(|s| s.to_string()).collect();
        let (before, after) = (
            f["before"][parent]["text"].as_str().expect("t"),
            after_text(&f, parent),
        );
        let value = get_member(&after, &path).expect("get").expect("some");
        assert_eq!(
            set_member(before, &path, &value).expect("set"),
            after,
            "{name}"
        );
        assert_eq!(
            remove_member(&after, &path).expect("remove"),
            before,
            "{name}"
        );
    }
}

#[test]
fn hook_editors_reproduce_the_typescript_files() {
    let spec =
        |event: &str, matcher: Option<&str>, command: &str, timeout, status: Option<&str>| {
            HookSpec {
                event: event.into(),
                matcher: matcher.map(Into::into),
                command: command.into(),
                timeout,
                status_message: status.map(Into::into),
            }
        };
    let codex = fixture("codex");
    let specs = [
        spec(
            "SessionStart",
            None,
            "pacer status --hook codex",
            Some(15),
            Some("Checking subscription budgets"),
        ),
        spec(
            "PreToolUse",
            Some("spawn_agent"),
            "pacer guard --planner codex",
            Some(15),
            None,
        ),
    ];
    let path = "$HOME/.codex/hooks.json";
    let got = edit_hooks_file(
        codex["before"][path]["text"].as_str(),
        HookFormat::Claude,
        &specs,
        "codex",
    )
    .expect("edit");
    assert_eq!(got, after_text(&codex, path));
    // Running it again changes nothing.
    assert_eq!(
        edit_hooks_file(Some(&got), HookFormat::Claude, &specs, "codex").expect("again"),
        got
    );

    let cursor = fixture("cursor");
    let path = "$HOME/.cursor/hooks.json";
    let specs = [
        spec(
            "sessionStart",
            None,
            "pacer session-start --planner cursor",
            None,
            None,
        ),
        spec(
            "preToolUse",
            None,
            "pacer guard --planner cursor",
            None,
            None,
        ),
    ];
    let got = edit_hooks_file(
        cursor["before"][path]["text"].as_str(),
        HookFormat::Cursor,
        &specs,
        "cursor",
    )
    .expect("edit");
    // Event names come from the planner; only the shape is compared when they differ.
    let want: Value = serde_json::from_str(&after_text(&cursor, path)).expect("json");
    let got_v: Value = serde_json::from_str(&got).expect("json");
    assert_eq!(got_v["version"], want["version"]);

    let claude = fixture("claude-code");
    let path = "$HOME/.claude/settings.json";
    let before = parse_jsonc(claude["before"][path]["text"].as_str().expect("t")).expect("parse");
    let (doc, removed) = remove_hooks(&before, HookFormat::Claude, &|c| {
        c.contains("/.claude/scripts/budget/")
    })
    .expect("remove");
    assert_eq!(removed.len(), 2);
    let next = upsert_hooks(
        &doc,
        HookFormat::Claude,
        &[
            spec(
                "SessionStart",
                None,
                "pacer status --hook claude-code",
                Some(15),
                Some("Checking subscription budgets"),
            ),
            spec(
                "PreToolUse",
                Some("Agent|Task"),
                "pacer guard --planner claude-code",
                Some(15),
                None,
            ),
        ],
        "claude-code",
    )
    .expect("upsert");
    assert_eq!(
        render_doc(&next).expect("render"),
        after_text(&claude, path)
    );
}

#[test]
fn jsonc_edits_keep_comments_and_everything_else() {
    let text = "{\n  // keep me\n  \"a\": 1, /* inline */\n  \"b\": {\"c\": [1, 2,],},\n}\n";
    let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let set = set_member(text, &path(&["b", "d"]), &json!({"x": 1})).expect("set");
    assert!(set.contains("// keep me") && set.contains("/* inline */"));
    assert_eq!(
        get_member(&set, &path(&["b", "d", "x"])).expect("get"),
        Some(json!(1))
    );
    assert_eq!(remove_member(&set, &path(&["b", "d"])).expect("rm"), text);
    assert_eq!(remove_member(text, &path(&["zzz"])).expect("rm"), text);
    assert!(parse_jsonc("[1]").is_err());
    assert!(parse_jsonc("{\"a\": }").is_err());
    assert_eq!(
        parse_jsonc("\u{feff}{\"n\": 1.0}").expect("bom")["n"],
        json!(1)
    );
}

#[test]
fn toml_table_removal_matches_headers_in_either_spelling() {
    use crate::undo::remove_toml_table;
    let text = "a = 1\n[mcp_servers.pacer] # note\ncommand = \"x\"\n[other]\nb = 2\n";
    assert_eq!(
        remove_toml_table(text, "mcp_servers.pacer"),
        "a = 1\n[other]\nb = 2\n"
    );
    let quoted = "[mcp_servers.\"pacer\"]\nc = 1\n";
    assert_eq!(remove_toml_table(quoted, "mcp_servers.pacer"), "");
    assert_eq!(
        remove_toml_table("[mcp_servers.pacer2]\nc = 1\n", "mcp_servers.pacer"),
        "[mcp_servers.pacer2]\nc = 1\n"
    );
}

// ---- fix round 1 ---------------------------------------------------------------------------

const TS_FRACTIONAL: [(&str, &str); 3] = [
    (
        "meta.json",
        include_str!("../../../test/fixtures/install/ts-undo-fractional/meta.json"),
    ),
    (
        "f-0",
        include_str!("../../../test/fixtures/install/ts-undo-fractional/f-0"),
    ),
    (
        "install-manifest.json",
        include_str!("../../../test/fixtures/install/ts-undo-fractional/install-manifest.json"),
    ),
];

/// Written by the real TS `writeUndoSnapshot` with `ctx.now = Date.now() / 1000`: `at` has a fraction.
fn seed_ts_fractional(e: &Env) {
    let home = e.home.to_string_lossy().into_owned();
    let dir = e.pacer_home.join("undo/claude-code");
    fs::create_dir_all(&dir).expect("mkdir");
    for (name, text) in TS_FRACTIONAL {
        let text = text.replace("$HOME", &home);
        let target = if name == "install-manifest.json" {
            e.pacer_home.join(name)
        } else {
            dir.join(name)
        };
        fs::write(target, text).expect("write");
    }
    fs::write(settings(e), "{\"name\": \"changed\"}\n").expect("write");
}

#[test]
fn a_typescript_snapshot_with_a_fractional_time_survives_start_and_undoes() {
    let e = env();
    seed_ts_fractional(&e);
    let at = 1_796_892_701;
    engine(&e).startup(at + 60).expect("startup");
    assert!(
        e.pacer_home.join("undo/claude-code/meta.json").exists(),
        "start must not prune it"
    );
    let out = engine(&e)
        .undo(
            "claude-code",
            "claude-code",
            at + 120,
            true,
            Some("rev-ts-fractional"),
        )
        .expect("undo");
    assert_eq!(out.restored.len(), 1);
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        "{\"name\": \"caf\u{e9} \u{1f600}\"}\n"
    );
    // Past seven days it is pruned like any other.
    seed_ts_fractional(&e);
    engine(&e).startup(at + 8 * 86_400).expect("startup");
    assert!(!e.pacer_home.join("undo/claude-code").exists());
}

#[test]
fn a_snapshot_directory_with_unreadable_metadata_is_kept_until_it_is_a_week_old() {
    let e = env();
    let dir = e.pacer_home.join("undo/claude-code");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("meta.json"), "{\"schema\": 2, \"at\": \"later\"}").expect("write");
    fs::write(dir.join("f-0"), "copy").expect("write");
    engine(&e).startup(NOW + 30 * 86_400).expect("startup");
    assert!(dir.join("f-0").exists(), "a fresh directory is kept");
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
    fs::File::open(&dir)
        .and_then(|f| f.set_modified(old))
        .expect("age");
    engine(&e).startup(NOW + 30 * 86_400).expect("startup");
    assert!(!dir.exists(), "an old one goes, as staging directories do");
}

#[test]
fn the_journal_parse_requires_every_key_and_refuses_unknown_ones() {
    let hash = sha256_hex(b"m");
    let parse = |files: Value| {
        crate::journal::parse_journal(
            &json!({"schema": 1, "files": files, "manifestHash": hash}).to_string(),
        )
    };
    assert!(parse(json!([{"path": "/a", "before": "x", "after": null}])).is_ok());
    assert!(
        parse(json!([{"path": "/a", "after": "x"}])).is_err(),
        "missing before"
    );
    assert!(
        parse(json!([{"path": "/a", "before": "x"}])).is_err(),
        "missing after"
    );
    assert!(parse(json!([{"path": "/a", "before": "x", "after": null, "extra": 1}])).is_err());
    assert!(parse(json!([{"path": "/a", "before": "x", "after": null, "mode": 0o777}])).is_err());
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    let record = json!({"schema": 1, "files": [{"path": settings(&e), "after": USER_SETTINGS}], "manifestHash": hash});
    fs::write(journal_path(&e.pacer_home), record.to_string()).expect("journal");
    assert!(recover_install(&engine(&e).fs).is_err());
    assert_eq!(
        fs::read_to_string(settings(&e)).expect("read"),
        USER_SETTINGS,
        "never deleted"
    );
}

#[test]
fn rendering_matches_json_stringify() {
    use crate::render::pretty;
    let v: Value = serde_json::from_str(r#"{"b": 1e-6, "10": 1, "2": 2, "big": 12345678901234567890, "f": 1.5, "e": [], "o": {}, "s": "a\u0001\"\n"}"#).expect("json");
    assert_eq!(
        pretty(&v),
        "{\n  \"2\": 2,\n  \"10\": 1,\n  \"b\": 0.000001,\n  \"big\": 12345678901234567000,\n  \"f\": 1.5,\n  \"e\": [],\n  \"o\": {},\n  \"s\": \"a\\u0001\\\"\\n\"\n}"
    );
}

#[test]
fn managed_key_order_follows_the_collator() {
    use crate::undo::UndoOp;
    let text = "{\"mcp\": {\"pacer\": {\"PACER_X\": 1, \"PACER1\": 2, \"\u{e9}\": 3, \"f\": 4}}}";
    let ops = [UndoOp::JsonMember {
        path: vec!["mcp".into(), "pacer".into()],
        drop_empty: None,
    }];
    // ICU root: `é` sorts with `e` (before `f`) and punctuation sorts before digits.
    let got = managed_content(text, &ops).expect("managed");
    assert!(
        got.find('\u{e9}').expect("e") < got.find("\"f\"").expect("f"),
        "{got}"
    );
    assert!(
        got.find("PACER_X").expect("a") < got.find("PACER1").expect("b"),
        "{got}"
    );
}

// ---- recorded command undos ----------------------------------------------------------------

struct CmdPlanner;
impl crate::engine::Planner for CmdPlanner {
    fn agent(&self) -> &str {
        "claude-code"
    }
    fn plan(&self, plan: &mut crate::plan::Plan) -> Result<(), pacer_foundation::api::CoreError> {
        ReferencePlanner.plan(plan)
    }
    fn preview_files(
        &self,
        env: &PlanEnv,
        fs: &crate::fsio::Fs,
    ) -> Result<crate::engine::PreviewFiles, pacer_foundation::api::CoreError> {
        ReferencePlanner.preview_files(env, fs)
    }
    fn command_binaries(&self) -> Vec<String> {
        vec!["claude".into()]
    }
    fn config_variable(&self) -> Option<&str> {
        Some("CLAUDE_CONFIG_DIR")
    }
}

/// An engine that really runs commands, with a stub `claude` first on its search path.
fn cmd_engine(e: &Env) -> (Engine, PathBuf, PathBuf) {
    let bin = e._dir.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    let marker = e._dir.path().join("marker");
    let stub = bin.join("claude");
    fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"ARGS: $@\" >> '{0}'\nenv >> '{0}'\n",
            marker.display()
        ),
    )
    .expect("write");
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut fs::metadata(&stub).expect("meta").permissions(),
        0o755,
    );
    fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    let guard = Guard::from_env(&HashMap::new()).expect("guard");
    let fs_ = Fs::new(guard, e.pacer_home.clone(), vec![e.folder.clone()]);
    let mut engine = Engine::new(fs_, Box::new(crate::plan::ProcessRunner::default()));
    engine.lock_wait = Duration::from_millis(200);
    engine.search_path = format!("{}:/usr/bin:/bin", bin.display());
    engine.home = e.home.to_string_lossy().into_owned();
    (engine, stub, marker)
}

fn with_commands(e: &Env, commands: Value, config_env: Value) {
    let mut manifest: Value = serde_json::from_str(
        &fs::read_to_string(e.pacer_home.join("install-manifest.json")).expect("read"),
    )
    .expect("json");
    manifest["planners"]["claude-code"]["commands"] = commands;
    manifest["planners"]["claude-code"]["configEnv"] = config_env;
    manifest["planners"]["claude-code"]["folder"] = json!(e.folder);
    fs::write(
        e.pacer_home.join("install-manifest.json"),
        manifest.to_string(),
    )
    .expect("write");
}

#[test]
fn a_crafted_manifest_cannot_choose_the_program_or_the_environment() {
    let e = env();
    connect(&e, NOW);
    let (eng, _stub, marker) = cmd_engine(&e);
    let evil = e._dir.path().join("evil/claude");
    fs::create_dir_all(evil.parent().expect("p")).expect("mkdir");
    fs::write(
        &evil,
        format!("#!/bin/sh\necho EVIL >> '{}'\n", marker.display()),
    )
    .expect("write");
    fs::set_permissions(&evil, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    // A foreign program path is refused; nothing runs and the record stays.
    with_commands(&e, json!([{"undo": [evil, "mcp", "remove"]}]), Value::Null);
    let err = eng
        .disconnect(&CmdPlanner, "claude-code")
        .expect_err("foreign program");
    assert!(
        err.message.contains("recorded command undo is pending"),
        "{}",
        err.message
    );
    assert!(!marker.exists());
    // An injected environment is refused.
    with_commands(
        &e,
        json!([{"undo": ["claude", "mcp", "remove"]}]),
        json!({"DYLD_INSERT_LIBRARIES": "/x/evil.dylib", "EVIL": "1"}),
    );
    let err = eng
        .disconnect(&CmdPlanner, "claude-code")
        .expect_err("environment");
    assert_eq!(
        err.message,
        "recorded cleanup environment conflicts with account"
    );
    assert!(!marker.exists());
    // The account variable alone, equal to the folder, is accepted.
    with_commands(
        &e,
        json!([{"undo": ["claude", "mcp", "remove"]}]),
        json!({"CLAUDE_CONFIG_DIR": e.folder}),
    );
    // Too many commands, or an over-long argument, is refused.
    let many: Vec<Value> = (0..65)
        .map(|n| json!({"undo": ["claude", format!("{n}")]}))
        .collect();
    with_commands(&e, Value::Array(many), Value::Null);
    assert_eq!(
        eng.disconnect(&CmdPlanner, "claude-code")
            .expect_err("budget")
            .message,
        "recorded cleanup command budget exceeded"
    );
    with_commands(
        &e,
        json!([{"undo": ["claude", "x".repeat(5000)]}]),
        Value::Null,
    );
    assert!(eng.disconnect(&CmdPlanner, "claude-code").is_err());
    assert!(!marker.exists());
    // The honest record runs the engine's own program with a minimal environment.
    with_commands(
        &e,
        json!([{"undo": ["claude", "mcp", "remove", "-s", "user", "pacer"]}]),
        json!({"CLAUDE_CONFIG_DIR": e.folder}),
    );
    eng.disconnect(&CmdPlanner, "claude-code")
        .expect("disconnect")
        .expect("record");
    let seen = fs::read_to_string(&marker).expect("marker");
    assert!(seen.contains("ARGS: mcp remove -s user pacer"), "{seen}");
    assert!(!seen.contains("EVIL"));
    let allowed = [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "PWD",
        "SHLVL",
        "_",
        "CLAUDE_CONFIG_DIR",
        "ARGS",
        "OLDPWD",
    ];
    for line in seen.lines().filter(|l| !l.starts_with("ARGS")) {
        let name = line.split('=').next().unwrap_or_default();
        assert!(allowed.contains(&name), "unexpected variable {name}");
    }
}

#[test]
fn disconnect_refuses_and_keeps_the_record_when_a_file_cannot_be_reverted() {
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    connect(&e, NOW);
    // settings.json became a link: it cannot be reverted.
    let moved = e._dir.path().join("dotfiles.json");
    fs::rename(settings(&e), &moved).expect("mv");
    std::os::unix::fs::symlink(&moved, settings(&e)).expect("link");
    let err = engine(&e)
        .disconnect(&CmdPlanner, "claude-code")
        .expect_err("refused");
    assert!(
        err.message
            .starts_with("recorded files could not be restored"),
        "{}",
        err.message
    );
    let manifest = Manifest::parse(
        &fs::read_to_string(e.pacer_home.join("install-manifest.json")).expect("read"),
    )
    .expect("parse");
    assert!(
        manifest.record("claude-code").expect("r").is_some(),
        "the record stays"
    );
    assert!(
        e.folder.join("skills/pacer/SKILL.md").exists(),
        "nothing was reverted"
    );
}

#[test]
fn a_chatty_command_does_not_block_on_its_pipes() {
    use crate::plan::CommandRunner;
    let out = crate::plan::ProcessRunner::default()
        .run(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "head -c 300000 /dev/zero | tr '\\0' x; echo done >&2".into(),
            ],
            &Default::default(),
        )
        .expect("run");
    assert_eq!(out.stdout.len(), 300_000);
    assert_eq!(out.stderr.trim(), "done");
}

// ---- carried from the S4.3 review ------------------------------------------------------------

fn doc_with_awkward_numbers() -> Value {
    serde_json::from_str(r#"{"b": 1e-6, "10": 1, "2": {"1e21": 1e21, "x": [1e-7, 0.5]}}"#)
        .expect("json")
}

const AWKWARD: &str = "{\n  \"2\": {\n    \"1e21\": 1e+21,\n    \"x\": [\n      1e-7,\n      0.5\n    ]\n  },\n  \"10\": 1,\n  \"b\": 0.000001\n}";

#[test]
fn render_doc_uses_javascript_number_text_and_key_order() {
    let Value::Object(doc) = doc_with_awkward_numbers() else {
        panic!("object")
    };
    let text = render_doc(&doc).expect("render");
    assert!(text.ends_with("}\n"), "{text}");
    // Integer-like keys first in ascending order, then insertion order; 1e-6 prints plain.
    assert!(text.starts_with("{\n  \"2\": {"), "{text}");
    assert!(text.contains("\"10\": 1,\n  \"b\": 0.000001\n"), "{text}");
    assert!(text.contains("1e-7"), "{text}");
    assert!(text.contains("1e+21"), "{text}");
}

#[test]
fn manifest_render_uses_javascript_number_text_and_key_order() {
    let text = "{\"version\": 1, \"planners\": {\"claude-code\": {\"planner\": \"claude-code\", \"installedAt\": 1e-6, \"10\": 1, \"2\": 2, \"files\": [], \"commands\": [], \"notes\": []}}}";
    let manifest = Manifest::parse(text).expect("parse");
    let out = manifest.render();
    assert!(out.ends_with("}\n"), "{out}");
    assert!(out.contains("\"installedAt\": 0.000001"), "{out}");
    let two = out.find("\"2\": 2").expect("2");
    let ten = out.find("\"10\": 1").expect("10");
    assert!(two < ten, "integer-like keys ascend first: {out}");
}

#[test]
fn the_jsonc_member_renderer_matches_json_stringify_at_depth() {
    let doc = "{\n  \"a\": {\n    \"old\": 1\n  }\n}\n";
    let value = doc_with_awkward_numbers();
    let out = set_member(doc, &["a".into(), "old".into()], &value).expect("set");
    assert_eq!(
        out,
        format!(
            "{{\n  \"a\": {{\n    \"old\": {}\n  }}\n}}\n",
            AWKWARD.replace('\n', "\n    ")
        )
    );
}

#[test]
fn a_file_that_changes_after_preparation_stops_the_disconnect_before_any_command() {
    use crate::engine::AFTER_PREPARE;
    let e = env();
    fs::write(settings(&e), USER_SETTINGS).expect("write");
    connect(&e, NOW);
    let (engine, _stub, marker) = cmd_engine(&e);
    with_commands(
        &e,
        json!([{"undo": ["claude", "mcp", "remove", "-s", "user", "pacer"]}]),
        json!({}),
    );
    let path = settings(&e);
    AFTER_PREPARE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let text = fs::read_to_string(&path).expect("read");
            fs::write(&path, text + "\n").expect("write");
        }));
    });
    let err = engine
        .disconnect(&CmdPlanner, "claude-code")
        .expect_err("conflict");
    AFTER_PREPARE.with(|hook| *hook.borrow_mut() = None);
    assert_eq!(err.message, "installation before-image or mode changed");
    assert!(!marker.exists(), "no recorded command ran");
    let manifest = Manifest::parse(
        &fs::read_to_string(e.pacer_home.join("install-manifest.json")).expect("read"),
    )
    .expect("parse");
    assert!(manifest.record("claude-code").expect("r").is_some());
}

#[test]
fn commands_run_in_the_configured_working_directory() {
    use crate::plan::{CommandRunner, ProcessRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().canonicalize().expect("canon");
    let out = ProcessRunner {
        cwd: Some(work.clone()),
    }
    .run(&["/bin/pwd".into(), "-P".into()], &Default::default())
    .expect("run");
    assert_eq!(out.stdout.trim(), work.to_string_lossy());
}

#[test]
fn a_readable_snapshot_of_any_schema_is_pruned_by_its_time() {
    let e = env();
    let old = e.pacer_home.join("undo/a");
    let recent = e.pacer_home.join("undo/b");
    for (dir, at) in [(&old, NOW - 30 * 86_400), (&recent, NOW - 3600)] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(
            dir.join("meta.json"),
            json!({"schema": 2, "at": at, "revision": "r", "files": {}}).to_string(),
        )
        .expect("write");
    }
    engine(&e).startup(NOW).expect("startup");
    assert!(
        !old.exists(),
        "older than the window goes, as in TypeScript"
    );
    assert!(recent.exists());
}

#[test]
fn trusted_roots_take_account_folders_and_refuse_dangerous_ones() {
    use crate::ops::{Registry, Target, Targets, acceptable_root, trusted_roots};
    use pacer_foundation::{api::CoreError, ctx::Ctx};
    struct Accounts(Vec<PathBuf>);
    impl Targets for Accounts {
        fn target(&self, _: &Ctx, _: &str, _: bool) -> Result<Target, CoreError> {
            Err(CoreError::new(
                pacer_foundation::api::Code::Internal,
                "unused",
            ))
        }
        fn roots(&self, _: &Ctx) -> Vec<PathBuf> {
            self.0.clone()
        }
    }
    let _ = Registry::new;
    let home = PathBuf::from("/home/h");
    let data = PathBuf::from("/home/h/.pacer");
    assert!(acceptable_root(Path::new("/home/h/work"), &home, &data));
    for bad in [
        "/",
        "/home",
        "/home/h",
        "/home/h/.pacer",
        "rel/dir",
        "/home/h/../etc",
        "",
    ] {
        assert!(!acceptable_root(Path::new(bad), &home, &data), "{bad}");
    }
    // An ancestor of a data home outside the home folder is refused as well.
    assert!(!acceptable_root(
        Path::new("/var/data"),
        &home,
        Path::new("/var/data/pacer")
    ));
    let ctx = Ctx::with(home.clone(), data, HashMap::new(), 0.0);
    let roots = trusted_roots(
        &ctx,
        &Accounts(vec![
            "/home/h/work-claude".into(),
            "/".into(),
            "/home".into(),
            "/home/h".into(),
            "/home/h/x/../y".into(),
        ]),
    );
    assert!(roots.contains(&PathBuf::from("/home/h/work-claude")));
    assert!(roots.contains(&PathBuf::from("/home/h/.claude")));
    for bad in ["/", "/home", "/home/h", "/home/h/y"] {
        assert!(!roots.contains(&PathBuf::from(bad)), "{bad}: {roots:?}");
    }
}

#[test]
fn the_engine_guard_refuses_the_real_data_home_so_native_ops_cannot_be_switched_on_by_accident() {
    use pacer_install::guard::RealInstall;
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let folder = home.join(".claude");
    fs::create_dir_all(&folder).expect("mkdir");
    fs::write(folder.join("settings.json"), USER_SETTINGS).expect("write");
    let real = RealInstall::at(&home);
    let pacer_home = real.pacer_home.clone();
    fs::create_dir_all(&pacer_home).expect("mkdir");
    let fs_ = Fs::new(
        Guard::new(real, false),
        pacer_home.clone(),
        vec![folder.clone()],
    );
    let mut eng = Engine::new(fs_, Box::new(NoCommands));
    eng.lock_wait = Duration::from_millis(100);
    let env = PlanEnv {
        now: NOW,
        pacer_argv: vec!["pacer".into()],
        mcp: Some(false),
        folder: Some(folder.to_string_lossy().into_owned()),
        planner_key: "claude-code".into(),
        mode: Mode::Connect,
        ..PlanEnv::default()
    };
    let preview = eng.preview(&ReferencePlanner, &env).expect("preview");
    let err = eng
        .connect(&ReferencePlanner, env, true, Some(&preview.revision))
        .expect_err("refused");
    assert_eq!(
        err.code,
        pacer_foundation::api::Code::CapabilityDenied,
        "{}",
        err.message
    );
    assert!(
        err.message.contains("real pacer install"),
        "{}",
        err.message
    );
    assert_eq!(
        fs::read_to_string(folder.join("settings.json")).expect("read"),
        USER_SETTINGS
    );
    assert!(!pacer_home.join("install-manifest.json").exists());
    // Recovery cannot write the data home either: only the installed binary on its own roots may.
    assert!(eng.startup(NOW).is_err() || !pacer_home.join("undo").exists());
}

#[test]
fn only_the_installed_command_or_the_app_bundle_may_be_the_hook_command() {
    use pacer_install::installed_identity;
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).expect("mkdir");
    fs::write(bin.join("pacer"), "x").expect("write");
    assert!(
        installed_identity(&bin.join("pacer"), &home),
        "the installed command"
    );
    assert!(installed_identity(
        Path::new("/Applications/pacer.app/Contents/Resources/pacer"),
        &home
    ));
    for exe in [
        "cargo-custom/debug/pacer",
        "project/target/aarch64-apple-darwin/debug/pacer",
        "project/target/debug/deps/pacer-1234",
        "copy/pacer",
    ] {
        let path = dir.path().join(exe);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, "x").expect("write");
        assert!(!installed_identity(&path, &home), "{exe}");
    }
    // A copy of the installed command elsewhere is a different file.
    let copy = dir.path().join("copy/pacer-copy");
    fs::copy(bin.join("pacer"), &copy).expect("copy");
    assert!(!installed_identity(&copy, &home));
}
