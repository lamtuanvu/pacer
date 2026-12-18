#![allow(clippy::unwrap_used)]
use super::*;
use crate::handback::registration_file;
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
    kind: &'static str,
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
        // The platform's own manager kind, so the registration file matches `registration_file`.
        Self::of(
            if cfg!(target_os = "macos") {
                "launchd"
            } else {
                "systemd"
            },
            pid,
        )
    }
    fn of(kind: &'static str, pid: u32) -> Self {
        Self(Mutex::new(Inner {
            kind,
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
        self.0.lock().unwrap().kind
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
    fn daemon_reload(&self, _: &str) -> Result<(), ServiceError> {
        let mut inner = self.0.lock().unwrap();
        let (_, file) = inner.job.as_ref().unwrap();
        let text = fs::read_to_string(file).unwrap();
        assert!(text.contains("KillMode=process\n"));
        assert!(!text.contains("KillMode=control-group"));
        inner.events.push("rewritten".into());
        Self::take_failure(&mut inner, "daemon-reload")?;
        inner.events.push("daemon-reload".into());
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

// ---- review round: B1, B2, B3 and the rest ----

fn ts_registration(r: &Rig, plist: bool) -> String {
    let home = r.w.roots.pacer_home.display();
    let exe = r.exe.display();
    let log = r.w.roots.logs_dir().join("serve.log");
    if plist {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- {MARKER} -->\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{LABEL}</string>\n<key>ProgramArguments</key><array><string>{exe}</string><string>serve</string></array>\n<key>EnvironmentVariables</key><dict><key>HOME</key><string>{}</string><key>PATH</key><string>/usr/bin</string><key>PACER_HOME</key><string>{home}</string></dict>\n<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>\n<key>ThrottleInterval</key><integer>10</integer><key>ProcessType</key><string>Standard</string>\n<key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string>\n</dict></plist>\n",
            r.w.roots.home.display(),
            log.display(),
            log.display()
        )
    } else {
        format!(
            "# {MARKER}\n[Unit]\nDescription=Pacer serve\n[Service]\nExecStart=\"{exe}\" \"serve\"\nEnvironment=\"HOME={}\"\nEnvironment=\"PATH=/usr/bin\"\nEnvironment=\"PACER_HOME={home}\"\nRestart=always\nRestartSec=10\nKillMode=process\nStandardOutput=\"append:{}\"\nStandardError=\"append:{}\"\n[Install]\nWantedBy=default.target\n",
            r.w.roots.home.display(),
            log.display(),
            log.display()
        )
    }
}

/// B1: the previous registration was written by TypeScript, which this renderer would not
/// load as it is; it comes back re-rendered, and the old job runs again.
fn ts_registration_is_restored(kind: &'static str) {
    let mut r = rig();
    r.manager = Scripted::of(kind, 4242);
    let plist = kind == "launchd";
    let probe = healthy(4242);
    let file = service(&r, &probe).file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let ts = ts_registration(&r, plist);
    fs::write(&file, &ts).unwrap();
    r.manager.load(&file, 7);
    r.manager.fail_next("bootstrap");
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(
        error
            .message()
            .contains("the previous service was started again"),
        "{error}"
    );
    let now = fs::read_to_string(&file).unwrap();
    assert_ne!(now, ts, "the file is this renderer's copy");
    let again = if plist {
        render::parse_plist(&now).and_then(|d| render::render_plist(&d))
    } else {
        render::parse_unit(&now).and_then(|d| render::render_unit(&d))
    };
    assert_eq!(again.unwrap(), now, "strictly this renderer's own text");
    assert!(now.contains(&r.exe.display().to_string()));
    let state = r.manager.state(LABEL).unwrap();
    assert!(state.loaded && state.running, "the old job is back");
    let backups = fs::read_dir(r.w.roots.pacer_home.join("backups/service")).unwrap();
    let kept: Vec<String> = backups
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert_eq!(kept, [ts], "the backup keeps the original bytes");
}

#[test]
fn a_typescript_plist_is_restored_re_rendered_when_the_new_service_fails() {
    ts_registration_is_restored("launchd");
}

#[test]
fn a_typescript_unit_is_restored_re_rendered_when_the_new_service_fails() {
    ts_registration_is_restored("systemd");
}

#[test]
fn the_reload_helper_restores_a_typescript_registration_re_rendered() {
    for kind in ["launchd", "systemd"] {
        let mut r = rig();
        r.manager = Scripted::of(kind, 4242);
        let probe = healthy(4242);
        let svc = service(&r, &probe);
        let file = svc.file();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "broken").unwrap();
        let dir = r.w.roots.pacer_home.join("backups/service");
        fs::create_dir_all(&dir).unwrap();
        let copy = dir.join(format!("{LABEL}.reload-1-1"));
        fs::write(&copy, ts_registration(&r, kind == "launchd")).unwrap();
        for _ in 0..5 {
            r.manager.fail_next("bootstrap");
        }
        let args = [
            LABEL.to_owned(),
            file.display().to_string(),
            copy.display().to_string(),
        ];
        assert_eq!(svc.run_reload(&args, timing()), 1);
        let now = fs::read_to_string(&file).unwrap();
        assert!(
            now.contains(&format!("{}", r.exe.display())),
            "{kind}: {now}"
        );
        assert!(r.manager.state(LABEL).unwrap().running, "{kind}");
        assert!(!copy.exists());
    }
}

/// B2: on systemd the job's MainPID is this process: `disable --now` would stop it, so the
/// detached helper does the reload, as on launchd.
#[test]
fn install_from_inside_a_systemd_unit_leaves_the_stop_to_the_helper() {
    let mut r = rig();
    r.manager = Scripted::of("systemd", 1);
    let home = r.w.roots.pacer_home.display().to_string();
    let probe = healthy(1);
    let svc = service(&r, &probe);
    let file = svc.file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, ts_registration(&r, false)).unwrap();
    let _ = home;
    r.manager.load(&file, 1);
    let asked: Mutex<Vec<reload::Reload>> = Mutex::default();
    let spawn = |request: &reload::Reload| {
        asked.lock().unwrap().push(request.clone());
        Ok(())
    };
    let mut svc = service(&r, &probe);
    svc.spawn_reload = &spawn;
    let report = svc.install(false).unwrap();
    assert!(report.reload_pending);
    assert!(
        r.manager.events().is_empty(),
        "never `disable --now` its own unit: {:?}",
        r.manager.events()
    );
    assert_eq!(asked.lock().unwrap().len(), 1);
}

/// B3: `PACER_BIN` that is, or resolves to, a development build is refused unless the real
/// install was asked for; the file name it resolves to must be pacer's.
#[test]
fn pacer_bin_naming_a_development_build_or_a_launcher_is_refused() {
    let mut r = rig();
    let probe = healthy(4242);
    let dev = r.w.dir.path().join("x/target/debug/pacer");
    script(&dev, "#!/bin/sh\n");
    let stable = r.w.dir.path().join("stable");
    fs::create_dir_all(&stable).unwrap();
    let link = stable.join("pacer");
    std::os::unix::fs::symlink(&dev, &link).unwrap();
    let sh = stable.join("pacer-sh");
    std::os::unix::fs::symlink("/bin/sh", &sh).unwrap();
    for bin in [&dev, &link, &sh] {
        r.env.insert("PACER_BIN".into(), bin.display().to_string());
        let error = service(&r, &probe).install(false).unwrap_err();
        assert!(matches!(error, Failure::NotAllowed(_)), "{bin:?}: {error}");
        assert!(
            error.message().contains("development build")
                || error.message().contains("not a pacer executable"),
            "{error}"
        );
        assert!(!service(&r, &probe).file().exists(), "{bin:?}");
        assert!(r.manager.events().is_empty(), "no manager call: {bin:?}");
    }
    // With the real install asked for, a development build is the caller's decision.
    r.env.insert("PACER_BIN".into(), link.display().to_string());
    r.env.insert("PACER_ALLOW_REAL_INSTALL".into(), "1".into());
    service(&r, &probe).install(false).unwrap();
}

/// N5: a marked file that does not parse does not skip the owner check.
#[test]
fn a_marked_file_that_cannot_be_read_needs_replace() {
    let r = rig();
    let probe = healthy(4242);
    let file = service(&r, &probe).file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, format!("# {MARKER}\n<!-- {MARKER} -->\nnonsense\n")).unwrap();
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(matches!(error, Failure::Conflict(_)), "{error}");
    assert!(error.message().contains("--replace"), "{error}");
    service(&r, &probe).install(true).unwrap();
}

/// A TypeScript unit has no label line: its owner is still read.
#[test]
fn a_typescript_units_owner_is_read_without_a_label_line() {
    let mut r = rig();
    r.manager = Scripted::of("systemd", 4242);
    let probe = healthy(4242);
    let file = service(&r, &probe).file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let other = ts_registration(&r, false).replace(
        &r.w.roots.pacer_home.display().to_string(),
        "/elsewhere/.pacer",
    );
    fs::write(&file, other).unwrap();
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(error.message().contains("/elsewhere/.pacer"), "{error}");
}

/// N9: `--replace` over a loaded job with no file is refused: it could not be put back.
#[test]
fn replace_over_a_loaded_job_without_a_file_is_refused() {
    let r = rig();
    let probe = healthy(4242);
    r.manager.load(Path::new("/nowhere"), 9);
    let error = service(&r, &probe).install(true).unwrap_err();
    assert!(matches!(error, Failure::NotAllowed(_)), "{error}");
    assert!(error.message().contains("could not put it back"), "{error}");
    assert!(r.manager.events().is_empty());
    assert!(!service(&r, &probe).file().exists());
}

/// N4: the lock comes before the state probe, and the reload helper takes it too.
#[test]
fn the_install_lock_is_taken_first_and_the_helper_waits_for_it() {
    let r = rig();
    let probe = healthy(4242);
    let held = lock::acquire(&r.w.guard, &r.w.roots).unwrap();
    let error = service(&r, &probe).install(false).unwrap_err();
    assert!(matches!(error, Failure::Conflict(_)), "{error}");
    assert!(r.manager.events().is_empty());
    assert!(!service(&r, &probe).file().exists());
    let svc = service(&r, &probe);
    let args = [LABEL.to_owned(), svc.file().display().to_string()];
    let started = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        svc.install(false).unwrap_err();
        fs::create_dir_all(svc.file().parent().unwrap()).unwrap();
        let ts = ts_registration(&r, cfg!(target_os = "macos"));
        fs::write(svc.file(), ts).unwrap();
        assert_eq!(svc.run_reload(&args, timing()), 0);
    });
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert!(r.manager.state(LABEL).unwrap().running);
}

#[test]
fn unit_migration_ignores_commented_restart_before_service() {
    assert_unit_migration_stays_in_service("# RestartSec=10\n", "RestartSec=10\n");
}

#[test]
fn unit_migration_ignores_commented_service_before_service() {
    assert_unit_migration_stays_in_service("# [Service]\n", "RestartSec=5\n");
}

fn assert_unit_migration_stays_in_service(comment: &str, restart: &str) {
    let unit = format!("[Unit]\n# {MARKER}\n{comment}Description=pacer service\n");
    let text = format!(
        "{unit}[Service]\nExecStart=/fixture/pacer serve\n{restart}KillMode=control-group\n[Install]\nWantedBy=default.target\n"
    );
    let migrated = current_unit_text(&text);
    let (before, service) = migrated.split_once("\n[Service]\n").unwrap();
    assert_eq!(format!("{before}\n"), unit);
    let service = service.split_once("[Install]\n").unwrap().0;
    assert_eq!(service.matches("KillMode=process\n").count(), 1);
    assert!(!service.contains("KillMode=control-group"));
    assert_eq!(current_unit_text(&migrated), migrated);
}

#[test]
fn unit_migration_removes_kill_mode_globally_and_uses_first_restart_line() {
    let text = format!(
        "[Unit]\n# {MARKER}\nKillMode=unit-value\nRestartSec=10\n[Service]\nKillMode=control-group\nRestartSec=10\n[Install]\nKillMode=install-value\n"
    );
    assert_eq!(
        current_unit_text(&text),
        format!(
            "[Unit]\n# {MARKER}\nRestartSec=10\nKillMode=process\n[Service]\nRestartSec=10\n[Install]\n"
        )
    );
}

#[test]
fn unit_migration_removes_overriding_kill_mode_in_repeated_service_sections() {
    let text = format!("# {MARKER}\n[Service]\nRestartSec=10\n[Service]\nKillMode=control-group\n");
    let migrated = current_unit_text(&text);
    assert_eq!(
        migrated,
        format!("# {MARKER}\n[Service]\nRestartSec=10\nKillMode=process\n[Service]\n")
    );
    assert_eq!(
        migrated
            .lines()
            .filter(|line| line.starts_with("KillMode="))
            .collect::<Vec<_>>(),
        ["KillMode=process"]
    );
    assert_eq!(current_unit_text(&migrated), migrated);
}

#[test]
fn unit_migration_without_insertion_anchor_returns_cleaned_text() {
    let text = format!("# {MARKER}\nKillMode=control-group\n# [Service]\nKillMode=unterminated");
    assert_eq!(
        current_unit_text(&text),
        format!("# {MARKER}\n# [Service]\nKillMode=unterminated")
    );
}

#[test]
fn unit_migration_unterminated_restart_line_prevents_service_fallback() {
    let text = format!("# {MARKER}\n[Service]\nKillMode=control-group\nRestartSec=10");
    assert_eq!(
        current_unit_text(&text),
        format!("# {MARKER}\n[Service]\nRestartSec=10")
    );
}

#[test]
fn unit_migration_matches_javascript_line_terminators() {
    let cases = [
        (
            "CRLF KillMode is retained",
            "[Service]\nKillMode=control-group\r\n",
            "[Service]\nKillMode=process\nKillMode=control-group\r\n",
        ),
        (
            "CRLF RestartSec suppresses fallback",
            "[Service]\nRestartSec=10\r\nKillMode=old\n",
            "[Service]\nRestartSec=10\r\n",
        ),
        (
            "line starts after lone CR",
            "prefix\rKillMode=old\nRestartSec=10\n",
            "prefix\rRestartSec=10\nKillMode=process\n",
        ),
        (
            "line starts after line separator",
            "prefix\u{2028}KillMode=old\nRestartSec=10\n",
            "prefix\u{2028}RestartSec=10\nKillMode=process\n",
        ),
        (
            "line starts after paragraph separator",
            "prefix\u{2029}[Service]\nKillMode=old\n",
            "prefix\u{2029}[Service]\nKillMode=process\n",
        ),
        (
            "EOF KillMode is retained",
            "[Service]\nKillMode=control-group",
            "[Service]\nKillMode=process\nKillMode=control-group",
        ),
        (
            "commented RestartSec is ignored",
            "# RestartSec=10\n[Service]\nRestartSec=10\nKillMode=old\n",
            "# RestartSec=10\n[Service]\nRestartSec=10\nKillMode=process\n",
        ),
        (
            "commented Service is ignored",
            "# [Service]\n[Service]\nRestartSec=5\nKillMode=old\n",
            "# [Service]\n[Service]\nKillMode=process\nRestartSec=5\n",
        ),
        (
            "repeated Service cleanup is global",
            "[Service]\nRestartSec=10\n[Service]\nKillMode=control-group\n",
            "[Service]\nRestartSec=10\nKillMode=process\n[Service]\n",
        ),
        (
            "removal uses original line starts",
            "prefix\rKillMode=one\nKillMode=two\n[Service]\n",
            "prefix\r[Service]\nKillMode=process\n",
        ),
        (
            "RestartSec suffix must be exact",
            "[Service]\nRestartSec=100\n",
            "[Service]\nKillMode=process\nRestartSec=100\n",
        ),
        (
            "only first LF RestartSec is replaced",
            "RestartSec=10\r\nRestartSec=10\nRestartSec=10\n",
            "RestartSec=10\r\nRestartSec=10\nKillMode=process\nRestartSec=10\n",
        ),
    ];
    for (name, input, expected) in cases {
        let marked = format!("# {MARKER}\n{input}");
        assert_eq!(
            current_unit_text(&marked),
            format!("# {MARKER}\n{expected}"),
            "{name}"
        );
        assert_eq!(current_unit_text(input), input, "unmarked: {name}");
    }
    for terminator in ['\r', '\u{2028}', '\u{2029}'] {
        let text = format!("# {MARKER}\n[Service]\nRestartSec=10{terminator}KillMode=old\n");
        assert_eq!(
            current_unit_text(&text),
            format!("# {MARKER}\n[Service]\nRestartSec=10{terminator}")
        );
        let text = format!("# {MARKER}\nKillMode=kept{terminator}KillMode=removed\n");
        assert_eq!(
            current_unit_text(&text),
            format!("# {MARKER}\nKillMode=kept{terminator}")
        );
    }
}

#[test]
fn unit_migration_leaves_unmarked_units_unchanged() {
    let text = "[Unit]\n# RestartSec=10\n[Service]\nRestartSec=10\nKillMode=control-group\n";
    assert_eq!(current_unit_text(text), text);
}

#[test]
fn restart_migrates_managed_systemd_unit_before_reload_and_restart() {
    for mode in ["KillMode=control-group\n", ""] {
        let mut r = rig();
        r.manager = Scripted::of("systemd", 4242);
        let probe = healthy(4242);
        let svc = service(&r, &probe);
        let file = svc.file();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = render::render_unit(&svc.definition(&r.exe)).unwrap();
        fs::write(&file, text.replace("KillMode=process\n", mode)).unwrap();
        r.manager.load(&file, 4242);
        svc.restart().unwrap();
        assert_eq!(
            r.manager.events(),
            ["rewritten", "daemon-reload", "restart"]
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), current_unit_text(&text));
        svc.restart().unwrap();
        assert_eq!(r.manager.events().last().unwrap(), "restart");
        assert_eq!(r.manager.events().len(), 4);
    }
}

#[test]
fn unit_migration_reload_failure_does_not_restart() {
    let mut r = rig();
    r.manager = Scripted::of("systemd", 4242);
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    let file = svc.file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = render::render_unit(&svc.definition(&r.exe)).unwrap();
    fs::write(
        &file,
        text.replace("KillMode=process", "KillMode=control-group"),
    )
    .unwrap();
    r.manager.load(&file, 4242);
    r.manager.fail_next("daemon-reload");
    assert!(svc.restart().is_err());
    assert!(!r.manager.events().contains(&"restart".into()));
}

#[test]
fn ts_registration_migration_is_owned_idempotent_and_rolls_back() {
    let mut r = rig();
    // The migration rewrites a launchd plist, so this test drives the launchd manager on every OS.
    r.manager = Scripted::of("launchd", 4242);
    let old = render::render_plist(&def_for(&r, r.w.roots.pacer_home.to_str().unwrap(), None))
        .unwrap()
        .replace("<string>Standard</string>", "<string>Background</string>");
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    fs::create_dir_all(svc.file().parent().unwrap()).unwrap();
    fs::write(svc.file(), &old).unwrap();
    r.manager.load(&svc.file(), 4242);
    r.manager.fail_next("bootstrap");
    assert!(svc.migrate_registration().is_err());
    assert_eq!(
        fs::read_to_string(svc.file()).unwrap(),
        svc.reregistered(&old).unwrap()
    );
    // Existing rollback normalizes policy while preserving the old argv/environment.
    fs::write(svc.file(), &old).unwrap();
    assert!(svc.migrate_registration().unwrap());
    let events = r.manager.events();
    assert!(!svc.migrate_registration().unwrap());
    assert_eq!(r.manager.events(), events);
}

#[test]
fn ts_registration_migration_preserves_foreign_home_and_core_argv_is_repaired() {
    let mut r = rig();
    // The migration rewrites a launchd plist, so this test drives the launchd manager on every OS.
    r.manager = Scripted::of("launchd", 4242);
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    fs::create_dir_all(svc.file().parent().unwrap()).unwrap();
    let mut def = def_for(&r, "/tmp/foreign-pacer-fixture", None);
    def.argv[0] = r.exe.with_file_name("pacer-core").display().to_string();
    let old = render::render_plist(&def).unwrap();
    fs::write(svc.file(), &old).unwrap();
    assert!(matches!(
        svc.migrate_registration(),
        Err(Failure::Conflict(_))
    ));
    assert_eq!(fs::read_to_string(svc.file()).unwrap(), old);
    def.env.insert(
        "PACER_HOME".into(),
        r.w.roots.pacer_home.display().to_string(),
    );
    fs::write(svc.file(), render::render_plist(&def).unwrap()).unwrap();
    assert!(svc.migrate_registration().unwrap());
    assert_eq!(
        render::parse_plist(&fs::read_to_string(svc.file()).unwrap())
            .unwrap()
            .argv,
        vec![r.exe.display().to_string(), "serve".into()]
    );
}

#[test]
fn ts_linux_recording_reregisters_through_fake_on_either_platform() {
    let mut r = rig();
    r.manager = Scripted::of("systemd", 4242);
    let probe = healthy(4242);
    let svc = service(&r, &probe);
    let text = include_str!("../../../../test/fixtures/ts-install/service-linux.service")
        .replace("$PACER_HOME", r.w.roots.pacer_home.to_str().unwrap())
        .replace("$HOME", r.w.roots.home.to_str().unwrap())
        .replace("$BIN", r.exe.parent().unwrap().to_str().unwrap())
        .replace("$PORT", "4317");
    fs::create_dir_all(svc.file().parent().unwrap()).unwrap();
    fs::write(svc.file(), text).unwrap();
    r.manager.load(&svc.file(), 4242);
    assert!(svc.migrate_registration().unwrap());
    assert!(render::parse_unit(&fs::read_to_string(svc.file()).unwrap()).is_ok());
    assert!(!svc.migrate_registration().unwrap());
}

#[cfg(feature = "test-seams")]
#[test]
fn interrupted_migration_retries_activation_and_restart_loads_unloaded_label() {
    use crate::service_manager::fake::Fake;
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Interrupted {
        fake: Fake,
        interrupt: AtomicBool,
    }
    impl ServiceManager for Interrupted {
        fn kind(&self) -> &'static str {
            "launchd"
        }
        fn state(&self, label: &str) -> Result<JobState, ServiceError> {
            self.fake.state(label)
        }
        fn bootstrap(&self, label: &str, file: &Path) -> Result<(), ServiceError> {
            assert!(
                !self.interrupt.swap(false, Ordering::SeqCst),
                "simulated process interruption before bootstrap"
            );
            self.fake.bootstrap(label, file)
        }
        fn bootout(&self, label: &str) -> Result<(), ServiceError> {
            self.fake.bootout(label)
        }
        fn restart(&self, label: &str) -> Result<(), ServiceError> {
            self.fake.restart(label)
        }
        fn daemon_reload(&self, label: &str) -> Result<(), ServiceError> {
            self.fake.daemon_reload(label)
        }
    }
    let r = rig();
    let root = r.w.dir.path().join("fake-interruption");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("pid"), "4242").unwrap();
    let manager = Interrupted {
        fake: Fake::new(r.w.guard.clone(), root).with_kind("launchd"),
        interrupt: AtomicBool::new(false),
    };
    let probe = healthy(4242);
    let make_service = || {
        let mut svc = Service::new(&r.w.roots, &r.w.guard, &manager, &r.env, &r.exe);
        svc.probe = &probe;
        svc.me = Me { pid: 1, ppid: 2 };
        svc.wait = Duration::from_millis(100);
        svc
    };
    let svc = make_service();
    let old = render::render_plist(&def_for(&r, r.w.roots.pacer_home.to_str().unwrap(), None))
        .unwrap()
        .replace("<string>Standard</string>", "<string>Background</string>");
    fs::create_dir_all(svc.file().parent().unwrap()).unwrap();
    fs::write(svc.file(), svc.render(&svc.definition(&r.exe)).unwrap()).unwrap();
    manager.fake.bootstrap(LABEL, &svc.file()).unwrap();
    fs::write(svc.file(), old).unwrap();
    manager.interrupt.store(true, Ordering::SeqCst);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| svc.migrate_registration()))
            .is_err()
    );
    assert!(!manager.state(LABEL).unwrap().loaded);
    assert!(
        !fs::read_to_string(svc.file())
            .unwrap()
            .contains("<string>Background</string>")
    );
    // A new invocation sees a current definition but no loaded job, and completes activation.
    let retry = make_service();
    assert!(retry.migrate_registration().unwrap());
    let status = retry.status(Duration::from_millis(100)).unwrap();
    assert!(status.loaded && status.running && status.healthy);
    assert!(!retry.migrate_registration().unwrap());
    manager.bootout(LABEL).unwrap();
    make_service().restart().unwrap();
    let status = make_service().status(Duration::from_millis(100)).unwrap();
    assert!(status.loaded && status.running && status.healthy);
}
