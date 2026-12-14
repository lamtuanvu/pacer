//! S4.2 scenarios: the installation owner record, deference, handback and `uninstall --all`,
//! black-box through the CLI with the core off. Everything lives in the sandbox's temp
//! directory: its HOME, PACER_HOME, a fixture app bundle and (with `test-seams`) a recording
//! service manager standing in for launchctl/systemctl.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Output, Sandbox};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

const FIXTURE_OWNER: &str = include_str!("../../../test/fixtures/install/owner.canonical.json");

struct World {
    sb: Sandbox,
    app: PathBuf,
}

fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn world() -> World {
    let mut sb = Sandbox::new(Opts::core_off());
    let root = sb.home().parent().unwrap().to_path_buf();
    let app = root.join("app/pacer.app");
    sb.set_env("PACER_APP_PATH", &app.display().to_string());
    sb.set_env(
        "PACER_RELEASE_BASE",
        &format!("file://{}", sb.scratch("feed").display()),
    );
    script(
        &app.join("Contents/Resources/pacer"),
        "#!/bin/sh\necho app\n",
    );
    script(&app.join("Contents/MacOS/pacer"), "#!/bin/sh\n");
    World { sb, app }
}

impl World {
    fn bin(&self) -> PathBuf {
        self.sb.home().join(".local/bin")
    }
    fn link(&self) -> PathBuf {
        self.bin().join("pacer")
    }
    fn owner_file(&self) -> PathBuf {
        self.sb.pacer_home().join("owner.json")
    }
    fn app_cli(&self) -> PathBuf {
        self.app.join("Contents/Resources/pacer")
    }
    /// The desktop took over: the link points into the bundle and `owner.json` says so.
    fn desktop_owns(&self) {
        fs::create_dir_all(self.bin()).unwrap();
        symlink(self.app_cli(), self.link()).unwrap();
        let text = FIXTURE_OWNER.replace("\"cli\"", "\"desktop\"").replace(
            "/usr/local/bin/pacer",
            &self.app_cli().display().to_string(),
        );
        fs::write(self.owner_file(), text).unwrap();
    }
    fn backup(&self, stamp: &str, version: &str) -> PathBuf {
        let path = self.bin().join(format!("pacer.pre-app-{stamp}"));
        script(&path, &format!("#!/bin/sh\necho 'pacer {version}'\n"));
        path
    }
    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let mut names: Vec<_> = fs::read_dir(dir)
                .map(|d| d.flatten().collect())
                .unwrap_or_default();
            names.sort_by_key(|e| e.path());
            for entry in names {
                let path = entry.path();
                let kind = fs::symlink_metadata(&path).unwrap().file_type();
                if kind.is_dir() {
                    walk(&path, out);
                } else if kind.is_symlink() {
                    out.push((
                        path.clone(),
                        fs::read_link(&path)
                            .unwrap()
                            .display()
                            .to_string()
                            .into_bytes(),
                    ));
                } else {
                    out.push((path.clone(), fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.sb.home(), &mut out);
        walk(&self.sb.pacer_home(), &mut out);
        out
    }
}

fn assert_deferred(out: &Output, command: &str) {
    assert_eq!(out.code, 2, "{command}: {out:?}");
    assert!(
        out.stderr.contains(&format!(
            "pacer {command}: pacer is managed by the pacer app"
        )),
        "{command}: {}",
        out.stderr
    );
}

#[test]
fn s4_2_a_desktop_owner_makes_update_and_service_install_and_uninstall_defer_and_change_nothing() {
    let w = world();
    w.desktop_owns();
    let before = w.snapshot();
    assert_deferred(&w.sb.cli(&["update"]), "update");
    assert_deferred(&w.sb.cli(&["update", "--to", "9.9.9"]), "update");
    assert_deferred(&w.sb.cli(&["service", "install"]), "service");
    assert_deferred(&w.sb.cli(&["service", "install", "--replace"]), "service");
    assert_deferred(&w.sb.cli(&["service", "uninstall", "--yes"]), "service");
    assert_deferred(&w.sb.cli(&["uninstall", "--all", "--yes"]), "uninstall");
    assert_eq!(w.snapshot(), before, "nothing changed");
    // A read-only check does not defer; S4.7 now implements the verb natively.
    let check = w.sb.cli(&["update", "--check"]);
    assert_eq!(check.code, 0, "{check:?}");
    assert!(
        check.stdout.contains("Update checking disabled"),
        "{check:?}"
    );
}

fn assert_source_update(out: Output) {
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr
            .contains("refusing to replace the running updater executable"),
        "{out:?}"
    );
}

#[test]
fn s4_2_a_cli_owner_or_no_record_does_not_defer() {
    let w = world();
    assert_source_update(w.sb.cli(&["update"]));
    fs::create_dir_all(w.sb.pacer_home()).unwrap();
    fs::write(w.owner_file(), FIXTURE_OWNER).unwrap();
    // The CLI owns the installation: `service install` is not deferred. This development binary
    // is refused by the guard (the real label), never by the owner record.
    let out = w.sb.cli(&["service", "install"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("refusing to register the service")
            || out.stderr.contains("Refusing development service command"),
        "{}",
        out.stderr
    );
    assert!(!out.stderr.contains("managed by the pacer app"));
    // An executor session never upgrades.
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_ROLE", "executor");
    let out = sb.cli(&["update"]);
    assert_eq!(out.code, 2);
    assert!(
        out.stderr
            .contains("upgrades are not allowed from a delegated task"),
        "{}",
        out.stderr
    );
}

#[test]
fn s4_2_a_desktop_that_consented_before_the_record_existed_gets_one_and_then_defers() {
    let w = world();
    let config = if cfg!(target_os = "macos") {
        w.sb.home()
            .join("Library/Application Support/dev.pacer.desktop")
    } else {
        w.sb.home().join(".config/dev.pacer.desktop")
    };
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("consent.json"),
        r#"{"at":"2026-01-01T00:00:00Z","path":true,"keep":false}"#,
    )
    .unwrap();
    assert!(!w.owner_file().exists());
    assert_deferred(&w.sb.cli(&["update"]), "update");
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(w.owner_file()).unwrap()).unwrap();
    assert_eq!(record["owner"], "desktop");
    assert_eq!(record["executable"], w.app_cli().display().to_string());
    assert!(
        record["at"].is_u64(),
        "an integer, as the desktop's u64 needs"
    );
    assert_eq!(
        fs::metadata(w.owner_file()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn s4_2_release_ownership_refuses_with_no_backup_outside_the_bundle() {
    let w = world();
    w.desktop_owns();
    let before = w.snapshot();
    let out = w.sb.cli(&["update", "--release-ownership"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr.contains("nothing outside it to hand back to"),
        "{}",
        out.stderr
    );
    assert_eq!(w.snapshot(), before);
}

#[test]
fn s4_2_release_ownership_is_refused_while_tasks_run_unless_forced() {
    let w = world();
    w.desktop_owns();
    w.backup("20260101T000000Z", "0.2.0");
    let state = w.sb.pacer_home().join("state");
    fs::create_dir_all(&state).unwrap();
    tasks_db_with_a_running_task(&state.join("tasks.db"));
    let out = w.sb.cli(&["update", "--release-ownership"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr.contains("1 task and 0 sessions are running"),
        "{}",
        out.stderr
    );
    assert!(
        fs::symlink_metadata(w.link())
            .unwrap()
            .file_type()
            .is_symlink(),
        "still the app's link"
    );
}

/// A tasks.db as the TypeScript service leaves it, with one running task.
fn tasks_db_with_a_running_task(path: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL NULL, repo TEXT NULL, record TEXT NOT NULL, json_mtime REAL, archived INTEGER NOT NULL DEFAULT 0); INSERT INTO tasks(id,rev,state,record) VALUES ('t-20260101-000000-abcd',1,'running','{\"kind\":\"task\",\"brief\":{\"goal\":\"build it\"}}');").unwrap();
}

#[test]
fn s4_2_uninstall_all_removes_recorded_things_and_leaves_the_rest() {
    let w = world();
    let home = w.sb.home();
    let folder = home.join(".fakeagent");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("skill.md"), "pacer skill\n").unwrap();
    fs::write(folder.join("mine.txt"), "mine\n").unwrap();
    fs::write(folder.join("config.json"), "after\n").unwrap();
    let backup = w.sb.pacer_home().join("backups/config.json.bak");
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::write(&backup, "before\n").unwrap();
    let sha = |text: &[u8]| {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(text))
    };
    let manifest = serde_json::json!({"version": 1, "planners": {"fakeagent": {
    "planner": "fakeagent", "folder": folder, "commands": [], "notes": [],
    "files": [
        {"path": folder.join("skill.md"), "action": "created", "afterHash": sha(b"pacer skill\n"), "undo": []},
        {"path": folder.join("config.json"), "action": "edited", "exact": true, "backup": backup, "afterHash": sha(b"after\n"), "undo": []},
    ]}}});
    fs::write(
        w.sb.pacer_home().join("install-manifest.json"),
        manifest.to_string(),
    )
    .unwrap();
    fs::write(w.sb.pacer_home().join("strategy.yaml"), "x\n").unwrap();
    fs::write(
        home.join(".zshrc"),
        "a=1\n# >>> pacer >>>\nexport PATH=\"$HOME/.local/bin:$PATH\"\n# <<< pacer <<<\nb=2\n",
    )
    .unwrap();

    // Without --yes and without a terminal it refuses.
    let refused = w.sb.cli(&["uninstall", "--all"]);
    assert_eq!(refused.code, 2, "{refused:?}");
    assert!(w.sb.pacer_home().join("strategy.yaml").exists());

    let out = w.sb.cli(&["uninstall", "--all", "--yes"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!folder.join("skill.md").exists());
    assert_eq!(
        fs::read_to_string(folder.join("config.json")).unwrap(),
        "before\n"
    );
    assert_eq!(
        fs::read_to_string(folder.join("mine.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        fs::read_to_string(home.join(".zshrc")).unwrap(),
        "a=1\nb=2\n"
    );
    assert!(!w.sb.pacer_home().exists());
}

#[test]
fn s4_2_uninstall_all_json_reports_each_step() {
    let w = world();
    let out = w.sb.cli(&["uninstall", "--all", "--yes", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let report: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
    let kinds: Vec<_> = report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["home"]);
    assert_eq!(report["results"][0]["status"], "ok");
}

/// The incident of the first S4.2 build: a development binary in a directory not named
/// `target`, a handback with a registration under the real label, and no recording manager.
/// The real launchctl or systemctl must never run: the handback fails and changes nothing.
#[test]
fn s4_2_a_dev_binary_never_reaches_the_real_service_manager() {
    use pacer_install::render::{ServiceDef, render_plist, render_unit};
    let w = world();
    w.desktop_owns();
    let backup = w.backup("20260101T000000Z", "0.2.0");
    let label = if cfg!(target_os = "macos") {
        "com.pacer.serve"
    } else {
        "pacer-serve"
    };
    let def = ServiceDef {
        label: label.into(),
        argv: vec![w.app_cli().display().to_string(), "serve".into()],
        env: std::collections::BTreeMap::from([(
            "PACER_HOME".into(),
            w.sb.pacer_home().display().to_string(),
        )]),
        log: w
            .sb
            .pacer_home()
            .join("logs/serve.log")
            .display()
            .to_string(),
    };
    let (file, text) = if cfg!(target_os = "macos") {
        (
            w.sb.home()
                .join(format!("Library/LaunchAgents/{label}.plist")),
            render_plist(&def),
        )
    } else {
        (
            w.sb.home()
                .join(format!(".config/systemd/user/{label}.service")),
            render_unit(&def),
        )
    };
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, text.unwrap()).unwrap();
    let before = w.snapshot();
    let out = w.sb.cli(&["update", "--release-ownership"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("refusing to"), "{}", out.stderr);
    assert_eq!(
        w.snapshot(),
        before,
        "nothing changed, the link and the owner included"
    );
    assert!(backup.exists());
    assert_eq!(
        w.sb.cli(&["service", "install", "--release-ownership"])
            .code,
        1
    );
    // A desktop owner defers `uninstall --all` before it reaches any manager.
    let out = w.sb.cli(&["uninstall", "--all", "--yes"]);
    assert_eq!(out.code, 2, "{out:?}");
}

/// N9: with a test label the guard's label check does not apply, so only the refusing manager
/// stands between the verbs and the real launchd/systemd. Nothing changes, not even the link.
#[cfg(feature = "test-seams")]
#[test]
fn s4_2_the_refusing_manager_alone_stops_handback_and_uninstall_for_a_test_label() {
    use pacer_install::render::{ServiceDef, render_plist, render_unit};
    let mut w = world();
    // A test label, and no recording manager: only the refusing manager stands in the way.
    w.sb.set_env("PACER_TEST_SERVICE_LABEL", "com.pacer.test.n9");
    w.desktop_owns();
    w.backup("20260101T000000Z", "0.2.0");
    let label = "com.pacer.test.n9";
    let def = ServiceDef {
        label: label.into(),
        argv: vec![w.app_cli().display().to_string(), "serve".into()],
        env: std::collections::BTreeMap::from([(
            "PACER_HOME".into(),
            w.sb.pacer_home().display().to_string(),
        )]),
        log: w
            .sb
            .pacer_home()
            .join("logs/serve.log")
            .display()
            .to_string(),
    };
    let (file, text) = if cfg!(target_os = "macos") {
        (
            w.sb.home()
                .join(format!("Library/LaunchAgents/{label}.plist")),
            render_plist(&def),
        )
    } else {
        (
            w.sb.home()
                .join(format!(".config/systemd/user/{label}.service")),
            render_unit(&def),
        )
    };
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, text.unwrap()).unwrap();
    let before = w.snapshot();
    let out = w.sb.cli(&["update", "--release-ownership"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("refusing to query a service"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("nothing was changed"), "{}", out.stderr);
    assert_eq!(
        w.snapshot(),
        before,
        "the link, the backup and the owner are untouched"
    );
    // Uninstall as a cli owner: the service step fails, so nothing is removed.
    fs::write(w.owner_file(), FIXTURE_OWNER).unwrap();
    let out = w.sb.cli(&["uninstall", "--all", "--yes"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stdout.contains("refusing to query a service"),
        "{}",
        out.stdout
    );
    assert!(file.exists());
    assert!(
        w.sb.pacer_home().exists(),
        "a failed service step keeps PACER_HOME"
    );
}

#[cfg(feature = "test-seams")]
mod with_the_recording_service_manager {
    use super::*;
    use pacer_install::render::{ServiceDef, render_plist, render_unit};
    use std::collections::BTreeMap;

    fn registration(w: &World, exe: &Path) -> (PathBuf, String) {
        let label = "com.pacer.test.s42".to_owned();
        let def = ServiceDef {
            label: label.clone(),
            argv: vec![exe.display().to_string(), "serve".into()],
            env: BTreeMap::from([("PACER_HOME".into(), w.sb.pacer_home().display().to_string())]),
            log: w
                .sb
                .pacer_home()
                .join("logs/serve.log")
                .display()
                .to_string(),
        };
        let (file, text) = if cfg!(target_os = "macos") {
            (
                w.sb.home()
                    .join(format!("Library/LaunchAgents/{label}.plist")),
                render_plist(&def),
            )
        } else {
            (
                w.sb.home()
                    .join(format!(".config/systemd/user/{label}.service")),
                render_unit(&def),
            )
        };
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text.unwrap()).unwrap();
        (file, label)
    }

    fn with_manager(w: &mut World) -> PathBuf {
        let root = w.sb.home().parent().unwrap().join("svc");
        w.sb.set_env("PACER_TEST_SERVICE_ROOT", &root.display().to_string());
        w.sb.set_env("PACER_TEST_SERVICE_LABEL", "com.pacer.test.s42");
        w.sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
        root
    }

    fn events(root: &Path) -> Vec<String> {
        fs::read_to_string(root.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Put the job in the recording manager the way a running service would be.
    fn load(root: &Path, label: &str, file: &Path) {
        fs::create_dir_all(root.join("jobs")).unwrap();
        fs::write(
            root.join("jobs").join(format!("{label}.json")),
            serde_json::json!({"loaded": true, "running": true, "pid": 1, "file": file})
                .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn s4_2_release_ownership_restores_the_newest_backup_registers_it_and_records_cli() {
        let mut w = world();
        let root = with_manager(&mut w);
        w.desktop_owns();
        let old = w.backup("20250101T000000Z", "0.1.0");
        let new = w.backup("20260101T000000Z", "0.2.0");
        let (file, label) = registration(&w, &w.app_cli());
        load(&root, &label, &file);
        let out = w.sb.cli(&["update", "--release-ownership"]);
        assert_eq!(out.code, 0, "{out:?}");
        // The command link is the backup: a regular file with its content, the stamp gone.
        assert!(
            !fs::symlink_metadata(w.link())
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(fs::read_to_string(w.link()).unwrap().contains("0.2.0"));
        assert!(!new.exists() && old.exists());
        // The registration names the restored command and the job was reloaded.
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(&w.link().display().to_string()), "{text}");
        assert!(!text.contains(&w.app_cli().display().to_string()), "{text}");
        let log = events(&root);
        assert!(
            log.iter().any(|e| e == &format!("bootout {label}")),
            "{log:?}"
        );
        assert!(
            log.iter().any(|e| e == &format!("bootstrap {label}")),
            "{log:?}"
        );
        // owner.json says cli, in the shared format.
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(w.owner_file()).unwrap()).unwrap();
        assert_eq!(record["owner"], "cli");
        assert_eq!(record["executable"], w.link().display().to_string());
        // And the CLI no longer defers.
        assert_source_update(w.sb.cli(&["update"]));
    }

    #[test]
    fn s4_2_release_ownership_through_service_install_is_the_same_handback() {
        let mut w = world();
        let root = with_manager(&mut w);
        w.desktop_owns();
        w.backup("20260101T000000Z", "0.2.0");
        let (file, label) = registration(&w, &w.app_cli());
        load(&root, &label, &file);
        let out = w.sb.cli(&["service", "install", "--release-ownership"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(w.owner_file()).unwrap())
                .unwrap()["owner"],
            "cli"
        );
    }

    #[test]
    fn s4_2_a_registration_that_will_not_bootstrap_rolls_the_handback_back() {
        let mut w = world();
        let root = with_manager(&mut w);
        w.desktop_owns();
        let backup = w.backup("20260101T000000Z", "0.2.0");
        let (file, label) = registration(&w, &w.app_cli());
        load(&root, &label, &file);
        let before = fs::read_to_string(&file).unwrap();
        fs::create_dir_all(root.join("fail")).unwrap();
        fs::write(root.join("fail/bootstrap"), "").unwrap();
        let out = w.sb.cli(&["update", "--release-ownership"]);
        assert_eq!(out.code, 1, "{out:?}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            before,
            "the old registration is back"
        );
        assert_eq!(
            fs::read_link(w.link()).unwrap(),
            w.app_cli(),
            "the app's link is back"
        );
        assert!(backup.exists());
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(w.owner_file()).unwrap()).unwrap();
        assert_eq!(record["owner"], "desktop");
    }

    #[test]
    fn s4_2_uninstall_all_removes_the_registration_and_the_job() {
        let mut w = world();
        let root = with_manager(&mut w);
        let (file, label) = registration(&w, Path::new("/x/pacer"));
        load(&root, &label, &file);
        let out = w.sb.cli(&["uninstall", "--all", "--yes"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert!(!file.exists());
        assert!(
            events(&root)
                .iter()
                .any(|e| e == &format!("bootout {label}"))
        );
        assert!(!w.sb.pacer_home().exists());
    }

    #[test]
    fn s4_2_a_file_without_the_marker_is_never_removed() {
        let mut w = world();
        with_manager(&mut w);
        let file = if cfg!(target_os = "macos") {
            w.sb.home()
                .join("Library/LaunchAgents/com.pacer.test.s42.plist")
        } else {
            w.sb.home()
                .join(".config/systemd/user/com.pacer.test.s42.service")
        };
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "not pacer's").unwrap();
        let out = w.sb.cli(&["uninstall", "--all", "--yes"]);
        assert_eq!(out.code, 1, "{out:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "not pacer's");
    }
}
