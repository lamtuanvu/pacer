#![allow(clippy::unwrap_used)]
use super::*;
use crate::{
    handback::registration_file,
    owner::{Owner, write_owner},
    render::{ServiceDef, render_plist, render_unit},
    service_manager::{JobState, ServiceError},
    testkit::{World, world},
};
use std::{collections::BTreeMap, sync::Mutex};

struct Work(Vec<BlockingTask>);
impl WorkProbe for Work {
    fn active_tasks(&self) -> Result<Vec<BlockingTask>, String> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct Manager {
    loaded: Mutex<bool>,
    calls: Mutex<Vec<String>>,
}
impl ServiceManager for Manager {
    fn kind(&self) -> &'static str {
        "stub"
    }
    fn bootstrap(&self, label: &str, _: &Path) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("bootstrap {label}"));
        Ok(())
    }
    fn bootout(&self, label: &str) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(format!("bootout {label}"));
        *self.loaded.lock().unwrap() = false;
        Ok(())
    }
    fn restart(&self, _: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn state(&self, _: &str) -> Result<JobState, ServiceError> {
        let loaded = *self.loaded.lock().unwrap();
        Ok(JobState {
            loaded,
            running: loaded,
            pid: None,
        })
    }
}

fn sha(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn run(w: &World, work: &Work, manager: &Manager, args: Args, tty: bool) -> Outcome {
    let me = w.dir.path().join("bin-under-test/pacer");
    let cleanup = RecordedFiles {
        roots: &w.roots,
        guard: &w.guard,
    };
    let yes = |_: &str| true;
    let quiet = |_: &str| {};
    Uninstall {
        roots: &w.roots,
        guard: &w.guard,
        env: &w.env,
        current_exe: &me,
        work,
        agent: &cleanup,
        manager,
        args,
        tty,
        confirm: &yes,
        print: &quiet,
    }
    .run()
}

fn yes() -> Args {
    Args {
        yes: true,
        ..Args::default()
    }
}

fn register(w: &World, manager: &Manager) -> PathBuf {
    let def = ServiceDef {
        label: w.roots.service_label.clone(),
        argv: vec!["/x/pacer".into(), "serve".into()],
        env: BTreeMap::new(),
        log: w.roots.logs_dir().join("serve.log").display().to_string(),
    };
    let file = registration_file(&w.roots, &def.label);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = if cfg!(target_os = "macos") {
        render_plist(&def)
    } else {
        render_unit(&def)
    };
    fs::write(&file, text.unwrap()).unwrap();
    *manager.loaded.lock().unwrap() = true;
    file
}

/// An install with every recorded kind of thing, plus user files that must stay.
struct Install {
    created: PathBuf,
    edited: PathBuf,
    backup: PathBuf,
    service: PathBuf,
    zshrc: PathBuf,
    user_file: PathBuf,
}

fn install(w: &World, manager: &Manager) -> Install {
    let folder = w.roots.home.join(".fakeagent");
    fs::create_dir_all(&folder).unwrap();
    let created = folder.join("skill.md");
    fs::write(&created, "pacer skill\n").unwrap();
    let edited = folder.join("config.json");
    fs::write(&edited, "after\n").unwrap();
    let backup = w.roots.pacer_home.join("backups/config.json.bak");
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::write(&backup, "before\n").unwrap();
    let user_file = folder.join("mine.txt");
    fs::write(&user_file, "keep\n").unwrap();
    let manifest = serde_json::json!({"version": 1, "planners": {"fakeagent": {
    "planner": "fakeagent", "folder": folder, "commands": [], "notes": [],
    "files": [
        {"path": created, "action": "created", "afterHash": sha(b"pacer skill\n"), "undo": []},
        {"path": edited, "action": "edited", "exact": true, "backup": backup, "afterHash": sha(b"after\n"), "undo": []},
    ]}}});
    fs::write(
        w.roots.pacer_home.join("install-manifest.json"),
        manifest.to_string(),
    )
    .unwrap();
    let zshrc = w.roots.home.join(".zshrc");
    fs::write(&zshrc, "export A=1\n# >>> pacer >>>\nexport PATH=\"$HOME/.local/bin:$PATH\"\n# <<< pacer <<<\nexport B=2\n").unwrap();
    Install {
        created,
        edited,
        backup,
        service: register(w, manager),
        zshrc,
        user_file,
    }
}

#[test]
fn it_removes_what_was_recorded_restores_agent_files_and_keeps_the_rest() {
    let w = world();
    let manager = Manager::default();
    let i = install(&w, &manager);
    let out = run(&w, &Work(vec![]), &manager, yes(), false);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!i.created.exists(), "a file pacer created is removed");
    assert_eq!(
        fs::read_to_string(&i.edited).unwrap(),
        "before\n",
        "an edited file is restored"
    );
    assert!(!i.backup.exists());
    assert!(!i.service.exists(), "the registration is gone");
    assert_eq!(
        *manager.calls.lock().unwrap(),
        vec![format!(
            "bootout {}",
            if cfg!(target_os = "macos") {
                "com.pacer.test.kit"
            } else {
                "pacer-test-kit"
            }
        )]
    );
    assert_eq!(
        fs::read_to_string(&i.zshrc).unwrap(),
        "export A=1\nexport B=2\n"
    );
    assert_eq!(
        fs::read_to_string(&i.user_file).unwrap(),
        "keep\n",
        "unrelated files stay"
    );
    assert!(!w.roots.pacer_home.exists(), "PACER_HOME is removed");
    assert!(w.roots.bin_dir.exists());
}

#[test]
fn the_json_report_lists_the_plan_and_one_result_per_step() {
    let w = world();
    let manager = Manager::default();
    install(&w, &manager);
    let out = run(
        &w,
        &Work(vec![]),
        &manager,
        Args {
            yes: true,
            json: true,
            ..Args::default()
        },
        false,
    );
    let report: Value = serde_json::from_str(&out.out).unwrap();
    let kinds = |key: &str| {
        report[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["kind"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds("plan"),
        ["agent", "service", "path-block", "home", "binary"]
    );
    assert_eq!(kinds("results"), ["agent", "service", "path-block", "home"]);
    assert!(
        report["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "ok")
    );
}

#[test]
fn a_user_edit_after_the_connect_blocks_the_agent_step_and_keeps_the_home() {
    let w = world();
    let manager = Manager::default();
    let i = install(&w, &manager);
    fs::write(&i.edited, "the user changed this\n").unwrap();
    let out = run(&w, &Work(vec![]), &manager, yes(), false);
    assert_eq!(out.code, 1);
    assert!(
        out.out.contains("changed since pacer edited it"),
        "{}",
        out.out
    );
    assert_eq!(
        fs::read_to_string(&i.edited).unwrap(),
        "the user changed this\n"
    );
    assert!(
        i.created.exists(),
        "nothing was changed for that integration"
    );
    assert!(i.backup.exists());
    assert!(
        w.roots.pacer_home.exists(),
        "the home keeps the recovery state"
    );
    assert!(
        out.out
            .contains("kept: recorded agent, plugin or service cleanup failed")
    );
}

#[test]
fn running_or_queued_tasks_refuse_unless_forced() {
    let w = world();
    let manager = Manager::default();
    install(&w, &manager);
    let busy = Work(vec![BlockingTask {
        id: "t-1".into(),
        state: "queued".into(),
        goal: "do it".into(),
    }]);
    let out = run(&w, &busy, &manager, yes(), false);
    assert_eq!(out.code, 2);
    assert!(
        out.err
            .contains("refusing to uninstall while delegated tasks are running or queued"),
        "{}",
        out.err
    );
    assert!(w.roots.pacer_home.exists());
    let json = run(
        &w,
        &busy,
        &manager,
        Args {
            yes: true,
            json: true,
            ..Args::default()
        },
        false,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&json.out).unwrap()["blocked_by_tasks"][0]["id"],
        "t-1"
    );
    let forced = run(
        &w,
        &busy,
        &manager,
        Args {
            yes: true,
            force: true,
            ..Args::default()
        },
        false,
    );
    assert_eq!(forced.code, 0, "{forced:?}");
    assert!(forced.out.contains("warning: forcing uninstall"));
}

#[test]
fn a_non_interactive_run_needs_yes() {
    let w = world();
    let manager = Manager::default();
    let out = run(&w, &Work(vec![]), &manager, Args::default(), false);
    assert_eq!(out.code, 2);
    assert!(
        out.err.contains("non-TTY uninstall requires confirmation"),
        "{}",
        out.err
    );
    assert!(w.roots.pacer_home.exists());
}

#[test]
fn a_service_file_without_the_marker_is_refused_and_kept() {
    let w = world();
    let manager = Manager::default();
    let file = registration_file(&w.roots, &w.roots.service_label.clone());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "somebody else's job").unwrap();
    let out = run(&w, &Work(vec![]), &manager, yes(), false);
    assert_eq!(out.code, 1, "{out:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "somebody else's job");
    assert!(manager.calls.lock().unwrap().is_empty());
}

#[test]
fn the_desktops_link_is_removed_and_a_desktop_owner_refuses_everything() {
    let w = world();
    let manager = Manager::default();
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
    let refused = run(&w, &Work(vec![]), &manager, yes(), false);
    assert_eq!(refused.code, 2);
    assert!(
        refused.err.contains("pacer is managed by the pacer app"),
        "{}",
        refused.err
    );
    assert!(fs::symlink_metadata(&w.roots.cli).is_ok());
    write_owner(&w.guard, &w.roots, Owner::Cli, "/x/pacer", 2).unwrap();
    let out = run(&w, &Work(vec![]), &manager, yes(), false);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(fs::symlink_metadata(&w.roots.cli).is_err());
    assert!(w.roots.app_cli().exists(), "the app itself is untouched");
}

#[test]
fn the_binary_goes_only_with_binary_and_never_from_inside_an_app_bundle() {
    let w = world();
    let manager = Manager::default();
    w.app();
    let mut env = w.env.clone();
    let bin = w.roots.bin_dir.join("pacer-copy");
    fs::write(&bin, "x").unwrap();
    env.insert("PACER_BIN".into(), bin.display().to_string());
    let me = w.dir.path().join("x");
    let go = |env: &HashMap<String, String>, args: Args| {
        let cleanup = RecordedFiles {
            roots: &w.roots,
            guard: &w.guard,
        };
        Uninstall {
            roots: &w.roots,
            guard: &w.guard,
            env,
            current_exe: &me,
            work: &Work(vec![]),
            agent: &cleanup,
            manager: &manager,
            args,
            tty: false,
            confirm: &|_| true,
            print: &|_| {},
        }
        .run()
    };
    assert_eq!(go(&env, yes()).code, 0);
    assert!(bin.exists(), "left in place without --binary");
    fs::create_dir_all(&w.roots.pacer_home).unwrap();
    assert_eq!(
        go(
            &env,
            Args {
                yes: true,
                binary: true,
                ..Args::default()
            }
        )
        .code,
        0
    );
    assert!(!bin.exists());
    env.insert("PACER_BIN".into(), w.roots.app_cli().display().to_string());
    fs::create_dir_all(&w.roots.pacer_home).unwrap();
    let out = go(
        &env,
        Args {
            yes: true,
            binary: true,
            ..Args::default()
        },
    );
    assert_eq!(out.code, 1);
    assert!(out.err.contains("remove the app instead"), "{}", out.err);
    assert!(w.roots.app_cli().exists());
}

#[test]
fn a_data_home_that_is_or_contains_the_account_home_is_refused() {
    let w = world();
    let manager = Manager::default();
    let mut env = w.env.clone();
    env.insert("PACER_HOME".into(), w.roots.home.display().to_string());
    let roots = InstallRoots::resolve(&env).unwrap();
    let me = w.dir.path().join("x");
    let cleanup = RecordedFiles {
        roots: &roots,
        guard: &w.guard,
    };
    let out = Uninstall {
        roots: &roots,
        guard: &w.guard,
        env: &env,
        current_exe: &me,
        work: &Work(vec![]),
        agent: &cleanup,
        manager: &manager,
        args: yes(),
        tty: false,
        confirm: &|_| true,
        print: &|_| {},
    }
    .run();
    assert_eq!(out.code, 1);
    assert!(
        out.err.contains("refusing to remove unsafe PACER_HOME"),
        "{}",
        out.err
    );
    assert!(w.roots.home.exists());
}

#[test]
fn the_guard_refuses_the_real_data_home_and_nothing_is_removed() {
    let w = world();
    let manager = Manager::default();
    let guard = Guard::new(
        crate::guard::RealInstall::at(&w.dir.path().join("home")),
        false,
    );
    let marker = w.roots.pacer_home.join("keep");
    fs::write(&marker, "x").unwrap();
    let me = w.dir.path().join("x");
    let cleanup = RecordedFiles {
        roots: &w.roots,
        guard: &guard,
    };
    let out = Uninstall {
        roots: &w.roots,
        guard: &guard,
        env: &w.env,
        current_exe: &me,
        work: &Work(vec![]),
        agent: &cleanup,
        manager: &manager,
        args: yes(),
        tty: false,
        confirm: &|_| true,
        print: &|_| {},
    }
    .run();
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.out.contains("real pacer install"), "{}", out.out);
    assert!(marker.exists());
}

#[test]
fn the_usage_is_strict() {
    let words = |s: &[&str]| s.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    assert!(parse_args(&words(&["--all", "--yes", "--json"])).is_ok());
    assert!(parse_args(&words(&["--yes"])).is_err());
    assert!(parse_args(&words(&["--all", "--nope"])).is_err());
}
