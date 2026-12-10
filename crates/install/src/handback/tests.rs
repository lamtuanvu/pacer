#![allow(clippy::unwrap_used)]
use super::*;
use crate::{
    owner::{read_owner, write_owner},
    testkit::{World, world},
    work::BlockingTask,
};
use std::cell::RefCell;

struct Work(Vec<BlockingTask>);
impl WorkProbe for Work {
    fn active_tasks(&self) -> Result<Vec<BlockingTask>, String> {
        Ok(self.0.clone())
    }
}

/// Records what it was asked to register; can be told to fail.
struct Stub {
    calls: RefCell<Vec<PathBuf>>,
    fail: bool,
}
impl Reregister for Stub {
    fn reregister(&self, executable: &Path) -> Result<Vec<String>, String> {
        self.calls.borrow_mut().push(executable.to_path_buf());
        if self.fail {
            Err("bootstrap failed".into())
        } else {
            Ok(vec![])
        }
    }
}

fn stub(fail: bool) -> Stub {
    Stub {
        calls: RefCell::default(),
        fail,
    }
}

fn run(w: &World, work: &Work, service: &dyn Reregister, force: bool) -> Outcome {
    Handback {
        roots: &w.roots,
        guard: &w.guard,
        env: &w.env,
        work,
        service,
        desktop_identifier: "dev.pacer.desktop.fixture",
        now: 1_800_000_000,
        force,
    }
    .run()
}

fn desktop_owned(w: &World) {
    w.app();
    w.app_link();
    write_owner(
        &w.guard,
        &w.roots,
        Owner::Desktop,
        &w.roots.app_cli().to_string_lossy(),
        1,
    )
    .unwrap();
}

#[test]
fn the_newest_stamp_wins_by_name_not_by_mtime() {
    let w = world();
    let old = w.backup("20250101T000000Z", "0.1");
    let new = w.backup("20260101T000000Z", "0.2");
    fs::write(w.roots.bin_dir.join("pacer.pre-app"), "x").unwrap();
    fs::write(w.roots.bin_dir.join("pacer.pre-app-test"), "x").unwrap();
    // Touch the old one so it is the newest by mtime.
    fs::write(&old, fs::read(&old).unwrap()).unwrap();
    assert_eq!(newest_pre_app_backup(&w.roots.bin_dir), Some(new));
}

#[test]
fn release_restores_the_backup_by_rename_registers_it_and_records_cli() {
    let w = world();
    desktop_owned(&w);
    let old = w.backup("20250101T000000Z", "0.1.0");
    let new = w.backup("20260101T000000Z", "0.2.0");
    let service = stub(false);
    let out = run(&w, &Work(vec![]), &service, false);
    assert_eq!(out.code, 0, "{out:?}");
    // The command link is the newest backup (a regular file now), the backup name is gone.
    assert!(
        !fs::symlink_metadata(&w.roots.cli)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(fs::read_to_string(&w.roots.cli).unwrap().contains("0.2.0"));
    assert!(!new.exists());
    assert!(old.exists(), "older backups stay");
    assert_eq!(*service.calls.borrow(), vec![w.roots.cli.clone()]);
    let record = read_owner(&w.roots).unwrap();
    assert_eq!(
        (record.owner, record.executable.as_str()),
        (Owner::Cli, w.roots.cli.to_str().unwrap())
    );
    assert_eq!(record.at, 1_800_000_000);
    // The desktop's Keep-mine files, so a running app stays attached.
    let dir = owner::desktop_config_dir(&w.roots, &w.env, "dev.pacer.desktop.fixture");
    let consent: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("consent.json")).unwrap()).unwrap();
    assert_eq!(
        (consent["keep"].clone(), consent["path"].clone()),
        (true.into(), false.into())
    );
    let choice: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("cli-choice.json")).unwrap()).unwrap();
    assert_eq!(choice["version"], "pacer 0.2.0");
}

#[test]
fn without_a_backup_outside_the_bundle_it_refuses_and_changes_nothing() {
    let w = world();
    desktop_owned(&w);
    let service = stub(false);
    let out = run(&w, &Work(vec![]), &service, false);
    assert_eq!(out.code, 2);
    assert!(
        out.err.contains("nothing outside it to hand back to"),
        "{}",
        out.err
    );
    assert!(
        fs::symlink_metadata(&w.roots.cli)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(service.calls.borrow().is_empty());
    assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Desktop);
}

#[test]
fn a_failed_registration_puts_the_app_link_back_and_keeps_the_owner() {
    let w = world();
    desktop_owned(&w);
    let backup = w.backup("20260101T000000Z", "0.2.0");
    let out = run(&w, &Work(vec![]), &stub(true), false);
    assert_eq!(out.code, 1);
    assert!(
        out.err.contains("the terminal command is unchanged"),
        "{}",
        out.err
    );
    assert_eq!(fs::read_link(&w.roots.cli).unwrap(), w.roots.app_cli());
    assert!(backup.exists(), "the backup name is back");
    assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Desktop);
}

#[test]
fn running_tasks_block_it_unless_forced() {
    let w = world();
    desktop_owned(&w);
    w.backup("20260101T000000Z", "0.2.0");
    let busy = Work(vec![BlockingTask {
        id: "t-1".into(),
        state: "running".into(),
        goal: "g".into(),
    }]);
    let service = stub(false);
    let out = run(&w, &busy, &service, false);
    assert_eq!(out.code, 2);
    assert!(
        out.err.contains("1 task and 0 sessions are running"),
        "{}",
        out.err
    );
    assert!(
        fs::symlink_metadata(&w.roots.cli)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(run(&w, &busy, &service, true).code, 0);
}

#[test]
fn a_command_that_is_not_the_apps_link_is_left_in_place() {
    let w = world();
    w.app();
    fs::write(&w.roots.cli, "mine").unwrap();
    w.backup("20260101T000000Z", "0.2.0");
    let out = run(&w, &Work(vec![]), &stub(false), false);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(fs::read_to_string(&w.roots.cli).unwrap(), "mine");
    assert!(out.out.contains("is not the app's link; left it in place"));
}

#[test]
fn a_link_to_a_deleted_app_is_still_the_apps_link() {
    let w = world();
    w.app_link(); // dangling: the bundle was never created here
    assert!(is_desktop_link(&w.roots.cli));
}

#[test]
fn the_guard_stops_a_restore_over_the_real_command() {
    let w = world();
    desktop_owned(&w);
    w.backup("20260101T000000Z", "0.2.0");
    let guard = Guard::new(
        crate::guard::RealInstall::at(&w.dir.path().join("home")),
        false,
    );
    let out = Handback {
        roots: &w.roots,
        guard: &guard,
        env: &w.env,
        work: &Work(vec![]),
        service: &stub(false),
        desktop_identifier: "x",
        now: 1,
        force: false,
    }
    .run();
    assert_eq!(out.code, 1);
    assert!(out.err.contains("real pacer install"), "{}", out.err);
    assert!(
        fs::symlink_metadata(&w.roots.cli)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn iso8601_matches_known_instants() {
    assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso8601(1_700_000_000), "2023-11-14T22:13:20.000Z");
    assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00.000Z");
}

#[cfg(feature = "test-seams")]
mod with_the_fake_manager {
    use super::*;
    use crate::service_manager::{ServiceManager, fake::Fake};

    fn registration(w: &World, exe: &Path) -> PathBuf {
        let def = ServiceDef {
            label: w.roots.service_label.clone(),
            argv: vec![exe.display().to_string(), "serve".into()],
            env: BTreeMap::from([(
                "PACER_HOME".into(),
                w.roots.pacer_home.display().to_string(),
            )]),
            log: w.roots.logs_dir().join("serve.log").display().to_string(),
        };
        let file = registration_file(&w.roots, &def.label);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = if cfg!(target_os = "macos") {
            render::render_plist(&def)
        } else {
            render::render_unit(&def)
        };
        fs::write(&file, text.unwrap()).unwrap();
        file
    }

    #[test]
    fn the_registration_is_rewritten_to_name_the_command_and_the_job_reloaded() {
        let w = world();
        desktop_owned(&w);
        w.backup("20260101T000000Z", "0.2.0");
        let root = w.dir.path().join("svc");
        let fake = Fake::new(w.guard.clone(), root.clone());
        let file = registration(&w, &w.roots.app_cli());
        fake.bootstrap(&w.roots.service_label, &file).unwrap();
        let service = ServiceReregister {
            roots: &w.roots,
            guard: &w.guard,
            manager: &fake,
            path_env: "/usr/bin",
            wait: Duration::from_secs(2),
        };
        let out = run(&w, &Work(vec![]), &service, false);
        assert_eq!(out.code, 0, "{out:?}");
        let def = if cfg!(target_os = "macos") {
            render::parse_plist(&fs::read_to_string(&file).unwrap())
        } else {
            render::parse_unit(&fs::read_to_string(&file).unwrap())
        }
        .unwrap();
        assert_eq!(
            def.argv,
            vec![w.roots.cli.display().to_string(), "serve".to_owned()]
        );
        assert_eq!(def.label, w.roots.service_label);
        let events = Fake::events(&root);
        assert_eq!(
            events
                .iter()
                .filter(|e| e.starts_with("bootstrap "))
                .count(),
            2,
            "{events:?}"
        );
        assert!(
            events.iter().any(|e| e.starts_with("bootout ")),
            "{events:?}"
        );
        assert!(fake.state(&w.roots.service_label).unwrap().running);
    }

    #[test]
    fn a_job_that_will_not_start_restores_the_old_registration_and_the_old_job() {
        let w = world();
        desktop_owned(&w);
        let backup = w.backup("20260101T000000Z", "0.2.0");
        let root = w.dir.path().join("svc");
        let fake = Fake::new(w.guard.clone(), root.clone());
        let file = registration(&w, &w.roots.app_cli());
        fake.bootstrap(&w.roots.service_label, &file).unwrap();
        let before = fs::read_to_string(&file).unwrap();
        Fake::fail_next(&root, "bootstrap").unwrap();
        let service = ServiceReregister {
            roots: &w.roots,
            guard: &w.guard,
            manager: &fake,
            path_env: "/usr/bin",
            wait: Duration::from_secs(1),
        };
        let out = run(&w, &Work(vec![]), &service, false);
        assert_eq!(out.code, 1, "{out:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        assert!(
            fake.state(&w.roots.service_label).unwrap().running,
            "the old job runs again"
        );
        assert_eq!(fs::read_link(&w.roots.cli).unwrap(), w.roots.app_cli());
        assert!(backup.exists());
        assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Desktop);
    }

    #[test]
    fn a_file_without_the_marker_is_never_overwritten() {
        let w = world();
        let file = registration_file(&w.roots, &w.roots.service_label.clone());
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "not ours").unwrap();
        let fake = Fake::new(w.guard.clone(), w.dir.path().join("svc"));
        let service = ServiceReregister {
            roots: &w.roots,
            guard: &w.guard,
            manager: &fake,
            path_env: "/usr/bin",
            wait: Duration::from_secs(1),
        };
        let error = service.reregister(&w.roots.cli).unwrap_err();
        assert!(error.contains("not a pacer registration"), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "not ours");
    }
}
