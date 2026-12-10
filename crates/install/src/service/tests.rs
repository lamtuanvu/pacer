#![allow(clippy::unwrap_used)]
use super::*;
use crate::{
    owner,
    testkit::{World, script, world},
};
use std::sync::Mutex;

const LABEL: &str = if cfg!(target_os = "macos") {
    "com.pacer.test.unit"
} else {
    "pacer-test-unit"
};

#[derive(Default)]
struct Inner {
    job: Option<(JobState, PathBuf)>,
    events: Vec<String>,
    fail: Vec<&'static str>,
    pid: u32,
}

/// A manager that keeps its jobs in memory and fails an operation when told to.
#[derive(Default)]
struct Scripted(Mutex<Inner>);

impl Scripted {
    fn new(pid: u32) -> Self {
        Self(Mutex::new(Inner {
            pid,
            ..Inner::default()
        }))
    }
    fn fail_next(&self, op: &'static str) {
        self.0.lock().unwrap().fail.push(op);
    }
    fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().events.clone()
    }
    fn load(&self, file: &Path, pid: u32) {
        self.0.lock().unwrap().job = Some((
            JobState {
                loaded: true,
                running: true,
                pid: Some(pid),
            },
            file.to_path_buf(),
        ));
    }
    fn take_failure(inner: &mut Inner, op: &'static str) -> Result<(), ServiceError> {
        match inner.fail.iter().position(|f| *f == op) {
            Some(at) => {
                inner.fail.remove(at);
                inner.events.push(format!("{op}-failed"));
                Err(ServiceError::Failed(format!("{op} failed (injected)")))
            }
            None => Ok(()),
        }
    }
}

impl ServiceManager for Scripted {
    fn kind(&self) -> &'static str {
        "launchd"
    }
    fn bootstrap(&self, _: &str, file: &Path) -> Result<(), ServiceError> {
        let mut inner = self.0.lock().unwrap();
        Self::take_failure(&mut inner, "bootstrap")?;
        inner.events.push(format!(
            "bootstrap {}",
            fs::read_to_string(file).unwrap_or_default().len()
        ));
        let pid = inner.pid;
        inner.job = Some((
            JobState {
                loaded: true,
                running: true,
                pid: Some(pid),
            },
            file.to_path_buf(),
        ));
        Ok(())
    }
    fn bootout(&self, _: &str) -> Result<(), ServiceError> {
        let mut inner = self.0.lock().unwrap();
        Self::take_failure(&mut inner, "bootout")?;
        inner.events.push("bootout".into());
        inner.job = None;
        Ok(())
    }
    fn restart(&self, _: &str) -> Result<(), ServiceError> {
        let mut inner = self.0.lock().unwrap();
        Self::take_failure(&mut inner, "restart")?;
        inner.events.push("restart".into());
        Ok(())
    }
    fn state(&self, _: &str) -> Result<JobState, ServiceError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .job
            .as_ref()
            .map(|(s, _)| s.clone())
            .unwrap_or_default())
    }
}

struct Rig {
    w: World,
    exe: PathBuf,
    manager: Scripted,
    env: HashMap<String, String>,
}

fn rig() -> Rig {
    let mut w = world();
    w.roots.service_label = LABEL.into();
    let exe = w.roots.bin_dir.join("pacer");
    script(&exe, "#!/bin/sh\n");
    let mut env = w.env.clone();
    env.insert(
        "PACER_HOME".into(),
        w.roots.pacer_home.display().to_string(),
    );
    env.insert("PATH".into(), "/usr/bin:/bin:relative/dir".into());
    Rig {
        w,
        exe,
        manager: Scripted::new(4242),
        env,
    }
}

fn healthy(pid: u32) -> impl Fn(u16, Duration) -> Health + Sync {
    move |_, _| Health {
        ok: true,
        pid: Some(pid),
    }
}

fn service<'a>(r: &'a Rig, probe: Probe<'a>) -> Service<'a> {
    let mut svc = Service::new(&r.w.roots, &r.w.guard, &r.manager, &r.env, &r.exe);
    svc.probe = probe;
    svc.wait = Duration::from_millis(300);
    svc.poll = Duration::from_millis(10);
    svc.me = Me { pid: 1, ppid: 2 };
    svc
}

fn def_for(r: &Rig, home: &str, port: Option<&str>) -> ServiceDef {
    let mut env = BTreeMap::from([("PACER_HOME".to_owned(), home.to_owned())]);
    if let Some(port) = port {
        env.insert("PACER_PORT".into(), port.into());
    }
    ServiceDef {
        label: LABEL.into(),
        argv: vec![r.exe.display().to_string(), "serve".into()],
        env,
        log: r.w.roots.logs_dir().join("serve.log").display().to_string(),
    }
}

fn write_registration(r: &Rig, def: &ServiceDef) -> PathBuf {
    let file = registration_file(&r.w.roots, LABEL);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = if cfg!(target_os = "macos") {
        render::render_plist(def)
    } else {
        render::render_unit(def)
    };
    fs::write(&file, text.unwrap()).unwrap();
    file
}

#[test]
fn install_writes_the_registration_activates_it_and_waits_for_health() {
    let r = rig();
    let probe = healthy(4242);
    let report = service(&r, &probe).install(false).unwrap();
    assert!(!report.reload_pending);
    let file = registration_file(&r.w.roots, LABEL);
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains(MARKER), "{text}");
    assert!(text.contains(&r.exe.display().to_string()), "{text}");
    assert!(
        text.contains("PACER_HOME") && text.contains("serve"),
        "{text}"
    );
    assert!(
        text.contains(&r.w.roots.bin_dir.display().to_string()),
        "the install dir is on the service PATH: {text}"
    );
    assert!(
        !text.contains("relative/dir"),
        "a relative PATH entry is dropped: {text}"
    );
    assert_eq!(
        r.manager.events(),
        ["bootstrap".to_owned() + " " + &text.len().to_string()]
    );
    let status = service(&r, &probe).status(Duration::from_secs(1)).unwrap();
    assert!(status.installed && status.loaded && status.running && status.healthy);
    assert!(status.binary_matches);
    assert_eq!(status.to_json()["healthy"], true);
}

#[test]
fn the_service_path_follows_detected_agent_clis_not_a_fixed_tool_list() {
    let mut r = rig();
    let tools = r.w.dir.path().join("tools");
    script(&tools.join("claude"), "#!/bin/sh\n");
    script(&tools.join("bun"), "#!/bin/sh\n");
    r.env.insert("PATH".into(), "/usr/bin".into());
    // Not on PATH: a detected agent is only found where PATH finds it.
    assert!(!service(&r, &healthy(1)).service_path().contains("tools"));
    r.env
        .insert("PATH".into(), format!("/usr/bin:{}", tools.display()));
    let path = service(&r, &healthy(1)).service_path();
    assert_eq!(path.matches("tools").count(), 1, "deduplicated: {path}");
    assert!(
        path.ends_with(&r.w.roots.bin_dir.display().to_string()),
        "{path}"
    );
}

#[test]
fn another_owner_blocks_install_until_replace() {
    let r = rig();
    let file = write_registration(&r, &def_for(&r, "/elsewhere/.pacer", Some("5555")));
    r.manager.load(&file, 9);
    let before = fs::read_to_string(&file).unwrap();
    let probe = healthy(4242);
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(matches!(error, Failure::Conflict(_)), "{error}");
    assert!(
        error.message().contains("/elsewhere/.pacer, port 5555"),
        "{error}"
    );
    assert!(error.message().contains("--replace"), "{error}");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before,
        "nothing changed"
    );
    assert!(r.manager.events().is_empty());
    service(&r, &probe).install(true).unwrap();
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains(&r.w.roots.pacer_home.display().to_string())
    );
}

#[test]
fn the_same_home_and_port_reinstalls_and_leaves_a_backup() {
    let r = rig();
    let home = r.w.roots.pacer_home.display().to_string();
    let file = write_registration(&r, &def_for(&r, &home, None));
    r.manager.load(&file, 4242);
    let probe = healthy(4242);
    service(&r, &probe).install(false).unwrap();
    let backups: Vec<_> = fs::read_dir(r.w.roots.pacer_home.join("backups/service"))
        .unwrap()
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        r.manager.events().first().map(String::as_str),
        Some("bootout")
    );
}

#[test]
fn a_failed_bootstrap_restores_the_old_file_and_the_old_job() {
    let r = rig();
    let home = r.w.roots.pacer_home.display().to_string();
    let file = write_registration(&r, &def_for(&r, &home, None));
    r.manager.load(&file, 7);
    let before = fs::read_to_string(&file).unwrap();
    r.manager.fail_next("bootstrap");
    let probe = healthy(4242);
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(
        error.message().contains("could not register the service"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains("previous registration was restored"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    let state = r.manager.state(LABEL).unwrap();
    assert!(
        state.loaded && state.running,
        "the old job is back: {state:?}"
    );
}

#[test]
fn a_service_that_never_gets_healthy_is_rolled_back_and_the_log_path_is_named() {
    let r = rig();
    let unhealthy = |_: u16, _: Duration| Health::default();
    let error = service(&r, &unhealthy).install(false).unwrap_err();
    let log = r.w.roots.logs_dir().join("serve.log").display().to_string();
    assert!(error.message().contains(&log), "{error}");
    assert!(
        !registration_file(&r.w.roots, LABEL).exists(),
        "no old file: the new one is removed"
    );
    assert!(
        !r.manager.state(LABEL).unwrap().loaded,
        "no old job: the new one is booted out"
    );
}

#[test]
fn a_health_pid_that_is_not_the_managers_is_not_healthy() {
    let r = rig();
    let wrong = healthy(1);
    let error = service(&r, &wrong).install(false).unwrap_err();
    assert!(error.message().contains("health pid mismatch"), "{error}");
}

#[test]
fn a_development_binary_is_refused_unless_pacer_bin_names_a_stable_one() {
    let mut r = rig();
    let dev = r.w.dir.path().join("target/debug");
    script(&dev.join("pacer"), "#!/bin/sh\n");
    r.exe = dev.join("pacer");
    let probe = healthy(4242);
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(
        error
            .message()
            .contains("Refusing development service command"),
        "{error}"
    );
    assert!(!registration_file(&r.w.roots, LABEL).exists());
    assert!(r.manager.events().is_empty());
    let stable = r.w.dir.path().join("stable/pacer");
    script(&stable, "#!/bin/sh\n");
    r.env
        .insert("PACER_BIN".into(), stable.display().to_string());
    service(&r, &probe).install(false).unwrap();
    assert!(
        fs::read_to_string(registration_file(&r.w.roots, LABEL))
            .unwrap()
            .contains("stable/pacer")
    );
    r.env.insert("PACER_BIN".into(), "relative/pacer".into());
    assert!(matches!(
        service(&r, &probe).install(true),
        Err(Failure::NotAllowed(_))
    ));
}

#[test]
fn uninstall_removes_a_pacer_registration_and_refuses_any_other_file() {
    let r = rig();
    let probe = healthy(4242);
    service(&r, &probe).install(false).unwrap();
    service(&r, &probe).uninstall().unwrap();
    assert!(!registration_file(&r.w.roots, LABEL).exists());
    assert!(!r.manager.state(LABEL).unwrap().loaded);
    let file = registration_file(&r.w.roots, LABEL);
    fs::write(&file, "something else\n").unwrap();
    let error = service(&r, &probe).uninstall().unwrap_err();
    assert!(
        error
            .message()
            .contains("refusing to remove unrecognized service file"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "something else\n");
    // Install does not overwrite it either.
    assert!(matches!(
        service(&r, &probe).install(true),
        Err(Failure::NotAllowed(_))
    ));
}

#[test]
fn install_from_inside_the_job_saves_the_file_and_leaves_the_reload_to_a_helper() {
    let r = rig();
    let home = r.w.roots.pacer_home.display().to_string();
    let file = write_registration(&r, &def_for(&r, &home, None));
    let old = fs::read_to_string(&file).unwrap();
    r.manager.load(&file, 1);
    let asked: Mutex<Vec<reload::Reload>> = Mutex::default();
    let spawn = |request: &reload::Reload| {
        asked.lock().unwrap().push(request.clone());
        Ok(())
    };
    let probe = healthy(1);
    let mut svc = service(&r, &probe);
    svc.spawn_reload = &spawn;
    let report = svc.install(false).unwrap();
    assert!(report.reload_pending);
    assert_eq!(report.notes, [RELOAD_AFTER_RETURN]);
    assert!(
        r.manager.events().is_empty(),
        "the job is not touched in-process"
    );
    let asked = asked.lock().unwrap();
    let previous = asked[0].previous.as_ref().unwrap();
    assert_eq!(fs::read_to_string(previous).unwrap(), old);
    assert_ne!(
        fs::read_to_string(&file).unwrap(),
        old,
        "the new registration is saved"
    );
}

#[test]
fn a_helper_that_cannot_start_leaves_the_saved_registration_and_says_so() {
    let r = rig();
    let home = r.w.roots.pacer_home.display().to_string();
    let file = write_registration(&r, &def_for(&r, &home, None));
    r.manager.load(&file, 1);
    let spawn = |_: &reload::Reload| Err(io::Error::other("no exec"));
    let probe = healthy(1);
    let mut svc = service(&r, &probe);
    svc.spawn_reload = &spawn;
    let error = svc.install(false).unwrap_err();
    assert!(
        error
            .message()
            .contains("saved, but pacer could not reload it"),
        "{error}"
    );
}

fn timing() -> reload::Timing {
    let t = Duration::from_millis(5);
    reload::Timing {
        delay: t,
        gap: t,
        stay: t,
    }
}

#[test]
fn the_reload_helper_loads_the_new_registration_and_drops_the_copy() {
    let r = rig();
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    svc.install(false).unwrap();
    let file = svc.file();
    let copy =
        r.w.roots
            .pacer_home
            .join("backups/service")
            .join(format!("{LABEL}.reload-1-1"));
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::write(&copy, "old").unwrap();
    let args = [
        LABEL.to_owned(),
        file.display().to_string(),
        copy.display().to_string(),
    ];
    assert_eq!(svc.run_reload(&args, timing()), 0);
    assert!(!copy.exists());
    assert!(r.manager.state(LABEL).unwrap().running);
}

#[test]
fn the_reload_helper_restores_the_previous_registration_when_the_new_one_does_not_load() {
    let r = rig();
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    svc.install(false).unwrap();
    let file = svc.file();
    let dir = r.w.roots.pacer_home.join("backups/service");
    fs::create_dir_all(&dir).unwrap();
    let copy = dir.join(format!("{LABEL}.reload-1-1"));
    let previous = fs::read_to_string(&file).unwrap();
    fs::write(&copy, &previous).unwrap();
    fs::write(&file, "broken").unwrap();
    // Five attempts fail with the new file; then the restored one loads.
    for _ in 0..5 {
        r.manager.fail_next("bootstrap");
    }
    let args = [
        LABEL.to_owned(),
        file.display().to_string(),
        copy.display().to_string(),
    ];
    assert_eq!(svc.run_reload(&args, timing()), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), previous);
    assert!(
        r.manager.state(LABEL).unwrap().running,
        "the previous job is running"
    );
}

#[test]
fn the_reload_helper_refuses_another_label_file_or_copy() {
    let r = rig();
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    let file = svc.file().display().to_string();
    let other = r.w.dir.path().join("x").display().to_string();
    for args in [
        vec!["com.pacer.serve".to_owned(), file.clone()],
        vec![LABEL.to_owned(), other.clone()],
        vec![LABEL.to_owned(), file.clone(), other],
        vec![],
    ] {
        assert_eq!(svc.run_reload(&args, timing()), 2, "{args:?}");
    }
    assert!(r.manager.events().is_empty());
}

#[test]
fn restart_asks_the_manager_and_status_reads_a_file_typescript_wrote() {
    let r = rig();
    let probe = healthy(4242);
    service(&r, &probe).restart().unwrap();
    assert_eq!(r.manager.events(), ["restart"]);
    let file = registration_file(&r.w.roots, LABEL);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let ts = if cfg!(target_os = "macos") {
        format!(
            "<?xml version=\"1.0\"?>\n<!-- {MARKER} -->\n<plist><dict>\n<key>ProgramArguments</key><array><string>/old/bin/pacer</string><string>serve</string></array></dict></plist>\n"
        )
    } else {
        format!("# {MARKER}\n[Service]\nExecStart=\"/old/bin/pacer\" \"serve\"\n")
    };
    fs::write(&file, ts).unwrap();
    let status = service(&r, &probe).status(Duration::from_secs(1)).unwrap();
    assert_eq!(status.binary_path.as_deref(), Some("/old/bin/pacer"));
    assert!(!status.binary_matches);
}

#[test]
fn a_successful_install_claims_ownership_for_the_cli() {
    let r = rig();
    let probe = healthy(4242);
    service(&r, &probe).install(false).unwrap();
    assert!(owner::claim_cli_ownership(&r.w.guard, &r.w.roots, &r.exe, 1).unwrap());
}

#[test]
fn the_verb_parser_keeps_the_typescript_usage() {
    use verbs::{Verb, parse};
    let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(
        parse(&words("status --json")),
        Ok(Verb::Status { json: true })
    );
    assert_eq!(parse(&words("logs -n 5")), Ok(Verb::Logs { lines: 5 }));
    assert_eq!(parse(&words("logs")), Ok(Verb::Logs { lines: 50 }));
    assert_eq!(
        parse(&words("install --replace")),
        Ok(Verb::Install {
            replace: true,
            release: false,
            force: false
        })
    );
    assert_eq!(
        parse(&words("uninstall --yes --stop-work")),
        Ok(Verb::Uninstall {
            stop_work: true,
            yes: true
        })
    );
    for bad in [
        "",
        "frob",
        "install --nope",
        "install --replace --replace",
        "status --json --json",
        "logs -n x",
        "logs -n",
        "logs -n -1",
        "restart now",
    ] {
        assert!(parse(&words(bad)).is_err(), "{bad}");
    }
}
