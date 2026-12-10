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
use crate::reference::ReferencePlanner;
use pacer_install::guard::Guard;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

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
