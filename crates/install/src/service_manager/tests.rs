#![allow(clippy::unwrap_used)]
use super::*;
use crate::guard::RealInstall;
use std::{fs, os::unix::fs::PermissionsExt};

fn guard(home: &Path) -> Guard {
    Guard::new(RealInstall::at(home), false)
}

fn env(root: &Path) -> HashMap<String, String> {
    HashMap::from([(TEST_SERVICE_ROOT_ENV.to_owned(), root.display().to_string())])
}

fn def_for(label: &str) -> crate::render::ServiceDef {
    crate::render::ServiceDef {
        label: label.to_owned(),
        argv: vec!["/opt/test/pacer".into(), "serve".into()],
        env: [("PACER_HOME".to_owned(), "/opt/test/home".to_owned())].into(),
        log: "/opt/test/serve.log".into(),
    }
}

fn plist_for(label: &str) -> String {
    crate::render::render_plist(&def_for(label)).unwrap()
}

fn unit_for(label: &str) -> String {
    crate::render::render_unit(&def_for(label)).unwrap()
}

/// A `launchctl` or `systemctl` stand-in that records its arguments.
fn recording_tool(dir: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join("calls.log");
    let tool = dir.join("tool");
    fs::write(
        &tool,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    (tool, log)
}

#[cfg(not(feature = "test-seams"))]
#[test]
fn without_the_test_seams_feature_the_service_root_variable_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let manager = service_manager(
        crate::gate::test_permit(),
        guard(dir.path()),
        &env(dir.path()),
    );
    assert_ne!(manager.kind(), "fake");
    assert!(!dir.path().join("jobs").exists());
}

#[cfg(feature = "test-seams")]
#[test]
fn with_the_feature_the_variable_selects_the_fake_and_its_absence_does_not() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        service_manager(
            crate::gate::test_permit(),
            guard(dir.path()),
            &env(dir.path())
        )
        .kind(),
        "fake"
    );
    assert_ne!(
        service_manager(
            crate::gate::test_permit(),
            guard(dir.path()),
            &HashMap::new()
        )
        .kind(),
        "fake"
    );
    let empty = HashMap::from([(TEST_SERVICE_ROOT_ENV.to_owned(), String::new())]);
    assert_ne!(
        service_manager(crate::gate::test_permit(), guard(dir.path()), &empty).kind(),
        "fake"
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn the_fake_registers_restarts_and_removes_a_job_and_records_events() {
    use super::fake::Fake;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("svc");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("record-calls"), "").unwrap();
    let file = dir.path().join("job.plist");
    fs::write(&file, plist_for(&test_label("t1"))).unwrap();
    let fake = Fake::new(guard(&dir.path().join("account")), root.clone());
    let label = test_label("t1");
    assert_eq!(fake.state(&label).unwrap(), JobState::default());
    fake.bootstrap(&label, &file).unwrap();
    assert!(fake.state(&label).unwrap().running);
    assert!(fake.bootstrap(&label, &file).is_err(), "double load");
    fake.stop(&label).unwrap();
    assert!(!fake.state(&label).unwrap().running);
    fake.restart(&label).unwrap();
    assert!(fake.state(&label).unwrap().running);
    fake.bootout(&label).unwrap();
    assert_eq!(fake.state(&label).unwrap(), JobState::default());
    assert!(fake.bootout(&label).is_err());
    assert_eq!(
        Fake::events(&root),
        [
            format!("bootstrap {label}"),
            format!("restart {label}"),
            format!("bootout {label}")
        ]
    );
    let calls: Vec<_> = fs::read_to_string(root.join("calls.log"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        calls,
        [
            "state",
            "bootstrap",
            "state",
            "bootstrap",
            "state",
            "restart",
            "state",
            "bootout",
            "state",
            "bootout"
        ]
        .map(|op| format!("{op} {label}"))
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn an_injected_failure_happens_once_and_changes_nothing() {
    use super::fake::Fake;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("svc");
    let file = dir.path().join("job.plist");
    fs::write(&file, plist_for(&test_label("t2"))).unwrap();
    let fake = Fake::new(guard(&dir.path().join("account")), root.clone());
    let label = test_label("t2");
    Fake::fail_next(&root, "bootstrap").unwrap();
    assert!(fake.bootstrap(&label, &file).is_err());
    assert_eq!(fake.state(&label).unwrap(), JobState::default());
    fake.bootstrap(&label, &file).unwrap();
}

#[cfg(feature = "test-seams")]
#[test]
fn the_fake_refuses_the_real_label_and_a_real_path_and_records_nothing() {
    use super::fake::Fake;
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let real = RealInstall::at(&account);
    let root = dir.path().join("svc");
    let fake = Fake::new(guard(&account), root.clone());
    let file = dir.path().join("job.plist");
    fs::write(&file, "x").unwrap();
    for label in ["com.pacer.serve", "pacer-serve.service"] {
        assert!(matches!(
            fake.bootstrap(label, &file),
            Err(ServiceError::Refused(_))
        ));
        assert!(matches!(fake.bootout(label), Err(ServiceError::Refused(_))));
        assert!(matches!(fake.restart(label), Err(ServiceError::Refused(_))));
    }
    assert!(matches!(
        fake.bootstrap(&test_label("t3"), &real.service_plist),
        Err(ServiceError::Refused(_))
    ));
    assert!(!root.exists());
}

#[test]
fn launchd_and_systemd_refuse_the_real_label_before_running_anything() {
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let real = RealInstall::at(&account);
    let (tool, log) = recording_tool(dir.path());
    let file = dir.path().join("job");
    fs::write(&file, "x").unwrap();
    let launchd =
        Launchd::new(crate::gate::test_permit(), guard(&account)).with_program(tool.clone());
    let systemd = SystemdUser::new(crate::gate::test_permit(), guard(&account)).with_program(tool);
    let managers: [&dyn ServiceManager; 2] = [&launchd, &systemd];
    for manager in managers {
        for label in ["com.pacer.serve", "pacer-serve.service"] {
            assert!(matches!(
                manager.bootstrap(label, &file),
                Err(ServiceError::Refused(_))
            ));
            assert!(matches!(
                manager.bootout(label),
                Err(ServiceError::Refused(_))
            ));
            assert!(matches!(
                manager.restart(label),
                Err(ServiceError::Refused(_))
            ));
        }
        assert!(matches!(
            manager.bootstrap(&test_label("t4"), &real.service_plist),
            Err(ServiceError::Refused(_))
        ));
    }
    assert!(!log.exists(), "the tool was never run");
}

#[test]
fn launchd_runs_launchctl_with_the_gui_domain_for_a_test_label() {
    let dir = tempfile::tempdir().unwrap();
    let (tool, log) = recording_tool(dir.path());
    let file = dir.path().join("job.plist");
    fs::write(&file, plist_for(&test_label("t5"))).unwrap();
    let launchd = Launchd::new(
        crate::gate::test_permit(),
        guard(&dir.path().join("account")),
    )
    .with_program(tool);
    let label = test_label("t5");
    launchd.bootstrap(&label, &file).unwrap();
    launchd.restart(&label).unwrap();
    launchd.bootout(&label).unwrap();
    let domain = gui_domain();
    let calls = fs::read_to_string(log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            format!("bootstrap {domain} {}", file.display()),
            format!("kickstart -k {domain}/{label}"),
            format!("bootout {domain}/{label}"),
        ]
    );
}

#[test]
fn systemd_enables_the_unit_for_a_test_label() {
    let dir = tempfile::tempdir().unwrap();
    let (tool, log) = recording_tool(dir.path());
    let file = dir.path().join("u.service");
    fs::write(&file, unit_for("pacer-test-t6")).unwrap();
    // `show` answers with the file the manager loaded.
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in show) echo 'FragmentPath={}'; echo 'DropInPaths=';; esac\n",
            log.display(),
            file.display()
        ),
    )
    .unwrap();
    let systemd = SystemdUser::new(
        crate::gate::test_permit(),
        guard(&dir.path().join("account")),
    )
    .with_program(tool);
    systemd.bootstrap("pacer-test-t6", &file).unwrap();
    let calls = fs::read_to_string(log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            "--user daemon-reload",
            "--user show pacer-test-t6.service --property=FragmentPath,DropInPaths",
            "--user enable --now pacer-test-t6.service"
        ]
    );
}

/// The unit the manager would load is not the file checked (another search-path entry), or has
/// a drop-in that can override its command: nothing is enabled.
#[test]
fn systemd_refuses_a_unit_loaded_from_elsewhere_or_with_a_drop_in() {
    for (fragment, drop_in) in [
        ("/etc/systemd/user/pacer-test-t7.service", ""),
        ("SELF", "/x/override.conf"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (tool, log) = recording_tool(dir.path());
        let file = dir.path().join("u.service");
        fs::write(&file, unit_for("pacer-test-t7")).unwrap();
        let fragment = if fragment == "SELF" {
            file.display().to_string()
        } else {
            fragment.to_owned()
        };
        fs::write(
            &tool,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in show) echo 'FragmentPath={fragment}'; echo 'DropInPaths={drop_in}';; esac\n",
                log.display()
            ),
        )
        .unwrap();
        let systemd = SystemdUser::new(
            crate::gate::test_permit(),
            guard(&dir.path().join("account")),
        )
        .with_program(tool);
        let error = systemd.bootstrap("pacer-test-t7", &file).unwrap_err();
        assert!(
            error.to_string().contains("refusing pacer-test-t7.service"),
            "{error}"
        );
        let calls = fs::read_to_string(log).unwrap();
        assert!(!calls.contains("enable"), "{calls}");
    }
}

#[test]
fn launchctl_print_output_is_read_for_state_and_pid() {
    let running = "gui/501/x = {\n\tstate = running\n\tpid = 4242\n}\n";
    assert_eq!(
        parse_launchctl_print(running),
        JobState {
            loaded: true,
            running: true,
            pid: Some(4242)
        }
    );
    let waiting = "gui/501/x = {\n\tstate = waiting\n}\n";
    assert_eq!(
        parse_launchctl_print(waiting),
        JobState {
            loaded: true,
            running: false,
            pid: None
        }
    );
}

/// Review finding 4: the manager registers the Label inside the file, not the argument.
#[test]
fn a_definition_that_hides_the_real_label_or_real_paths_is_refused_before_any_tool_runs() {
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let real = RealInstall::at(&account);
    let (tool, log) = recording_tool(dir.path());
    let launchd =
        Launchd::new(crate::gate::test_permit(), guard(&account)).with_program(tool.clone());
    let systemd = SystemdUser::new(crate::gate::test_permit(), guard(&account)).with_program(tool);
    let label = test_label("t7");
    type Edit = Box<dyn Fn(&mut crate::render::ServiceDef)>;
    let (cli, data, log_file) = (
        real.cli.display().to_string(),
        real.pacer_home.display().to_string(),
        real.pacer_home.join("logs/serve.log").display().to_string(),
    );
    let home = account.display().to_string();
    let edits: Vec<(&str, Edit)> = vec![
        (
            "real label",
            Box::new(|d| d.label = "com.pacer.serve".into()),
        ),
        (
            "other label",
            Box::new(|d| d.label = "com.pacer.test.other".into()),
        ),
        ("real cli", Box::new(move |d| d.argv[0] = cli.clone())),
        (
            "real data home",
            Box::new(move |d| {
                d.env.insert("PACER_HOME".into(), data.clone());
            }),
        ),
        (
            "real default home",
            Box::new(move |d| {
                d.env.remove("PACER_HOME");
                d.env.insert("HOME".into(), home.clone());
            }),
        ),
        ("real log", Box::new(move |d| d.log = log_file.clone())),
    ];
    let cases: Vec<_> = edits
        .into_iter()
        .map(|(what, edit)| {
            let mut d = def_for(&label);
            edit(&mut d);
            (what, d)
        })
        .collect();
    for (what, d) in cases {
        let plist = dir.path().join("hidden.plist");
        fs::write(&plist, crate::render::render_plist(&d).unwrap()).unwrap();
        assert!(launchd.bootstrap(&label, &plist).is_err(), "launchd {what}");
        let unit = dir.path().join("hidden.service");
        fs::write(&unit, crate::render::render_unit(&d).unwrap()).unwrap();
        assert!(systemd.bootstrap(&label, &unit).is_err(), "systemd {what}");
    }
    // The reviewer's probe: a bare plist that is not pacer's rendering.
    let bare = dir.path().join("innocent.plist");
    fs::write(
        &bare,
        "<plist><dict><key>Label</key><string>com.pacer.serve</string></dict></plist>",
    )
    .unwrap();
    assert!(launchd.bootstrap(&label, &bare).is_err());
    assert!(!log.exists(), "the tool was never run");
    // A matching, clean definition is accepted.
    let good = dir.path().join("good.plist");
    fs::write(&good, plist_for(&label)).unwrap();
    launchd.bootstrap(&label, &good).unwrap();
}

#[cfg(feature = "test-seams")]
#[test]
fn the_fake_applies_the_same_definition_check() {
    use super::fake::Fake;
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let root = dir.path().join("svc");
    let fake = Fake::new(guard(&account), root.clone());
    let plist = dir.path().join("hidden.plist");
    fs::write(&plist, plist_for("com.pacer.serve")).unwrap();
    assert!(fake.bootstrap(&test_label("t8"), &plist).is_err());
    fs::write(&plist, "x").unwrap();
    assert!(fake.bootstrap(&test_label("t8"), &plist).is_err());
    assert!(!root.exists());
}

// ---- review round 2 regressions ----

fn bootstrap_refused(file_name: &str, text: &str, label: &str) {
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let (tool, log) = recording_tool(dir.path());
    let file = dir.path().join(file_name);
    fs::write(&file, text).unwrap();
    let launchd =
        Launchd::new(crate::gate::test_permit(), guard(&account)).with_program(tool.clone());
    let systemd = SystemdUser::new(crate::gate::test_permit(), guard(&account)).with_program(tool);
    let manager: &dyn ServiceManager = if file_name.ends_with("plist") {
        &launchd
    } else {
        &systemd
    };
    assert!(manager.bootstrap(label, &file).is_err(), "{text}");
    assert!(!log.exists(), "the tool was never run");
}

#[test]
fn a_definition_with_no_data_home_is_refused_because_the_manager_supplies_the_real_home() {
    let label = test_label("r1");
    for env_edit in [0, 1, 2] {
        let mut d = def_for(&label);
        d.env.clear();
        match env_edit {
            1 => drop(d.env.insert("PACER_HOME".into(), String::new())),
            2 => {
                d.env.insert("HOME".into(), String::new());
            }
            _ => {}
        }
        bootstrap_refused("a.plist", &crate::render::render_plist(&d).unwrap(), &label);
        bootstrap_refused(
            "a.service",
            &crate::render::render_unit(&d).unwrap(),
            &label,
        );
    }
    // With the guard allowed there is nothing to protect.
    let dir = tempfile::tempdir().unwrap();
    let (tool, _) = recording_tool(dir.path());
    let mut d = def_for(&label);
    d.env.clear();
    let file = dir.path().join("a.plist");
    fs::write(&file, crate::render::render_plist(&d).unwrap()).unwrap();
    let unguarded =
        Launchd::new(crate::gate::test_permit(), Guard::user_verb_unguarded()).with_program(tool);
    unguarded.bootstrap(&label, &file).unwrap();
}

#[test]
fn a_crafted_file_that_is_not_pacers_exact_rendering_is_refused() {
    let label = test_label("r2");
    let good = plist_for(&label);
    // A comment decoy before the real Label, which names the real service.
    let hidden = good.replace(
        &format!("<key>Label</key><string>{label}</string>"),
        &format!("<!-- <key>Label</key><string>{label}</string> -->\n  <key>Label</key><string>com.pacer.serve</string>"),
    );
    bootstrap_refused("a.plist", &hidden, &label);
    // A numeric character reference that the manager decodes to the real label or program.
    let entity_label = "com.pacer.&#115;erve";
    bootstrap_refused("a.plist", &good.replace(&label, entity_label), entity_label);
    bootstrap_refused(
        "a.plist",
        &good.replace("/opt/test/pacer", "/opt/test/pac&#101;r"),
        &label,
    );
    // A decoy ProgramArguments in a comment, an extra key, trailing text.
    bootstrap_refused(
        "a.plist",
        &good.replace("  <key>ProgramArguments</key>", "<!-- <key>ProgramArguments</key><array><string>/x</string></array> -->\n  <key>ProgramArguments</key>"),
        &label,
    );
    bootstrap_refused(
        "a.plist",
        &good.replace(
            "  <key>RunAtLoad</key>",
            "  <key>Program</key><string>/bin/sh</string>\n  <key>RunAtLoad</key>",
        ),
        &label,
    );
    bootstrap_refused("a.plist", &format!("{good}<!-- more -->\n"), &label);
    // A unit with a second assignment on one line, and an extra directive.
    let unit = unit_for(&label);
    bootstrap_refused(
        "a.service",
        &unit.replace(
            "Environment=\"PACER_HOME=/opt/test/home\"",
            "Environment=\"HOME=/tmp/w\" \"PACER_HOME=/opt/test/home\"",
        ),
        &label,
    );
    bootstrap_refused(
        "a.service",
        &unit.replace("Restart=always", "Restart=always\nExecStartPre=/bin/true"),
        &label,
    );
    // The honest rendering is accepted.
    let dir = tempfile::tempdir().unwrap();
    let (tool, _) = recording_tool(dir.path());
    let file = dir.path().join("ok.plist");
    fs::write(&file, &good).unwrap();
    Launchd::new(
        crate::gate::test_permit(),
        guard(&dir.path().join("account")),
    )
    .with_program(tool)
    .bootstrap(&label, &file)
    .unwrap();
}

#[test]
fn an_empty_program_list_and_a_non_absolute_program_are_refused_without_panicking() {
    let label = test_label("r3");
    let good = plist_for(&label);
    bootstrap_refused(
        "a.plist",
        &good.replace(
            "    <string>/opt/test/pacer</string>\n    <string>serve</string>\n",
            "",
        ),
        &label,
    );
    bootstrap_refused("a.plist", &good.replace("/opt/test/pacer", "pacer"), &label);
    let unit = unit_for(&label);
    bootstrap_refused(
        "a.service",
        &unit.replace("ExecStart=\"/opt/test/pacer\" \"serve\"", "ExecStart="),
        &label,
    );
    bootstrap_refused(
        "a.service",
        &unit.replace("\"/opt/test/pacer\"", "\"pacer\""),
        &label,
    );
}

// ---- review round 3 regressions ----

#[test]
fn relative_data_home_home_and_log_paths_are_refused() {
    let label = test_label("r4");
    let account = tempfile::tempdir().unwrap();
    let rel_real = account
        .path()
        .join("x")
        .display()
        .to_string()
        .trim_start_matches('/')
        .to_owned();
    type Edit = Box<dyn Fn(&mut crate::render::ServiceDef)>;
    let r1 = rel_real.clone();
    let edits: Vec<(&str, Edit)> = vec![
        (
            "relative PACER_HOME",
            Box::new(move |d| {
                d.env.insert("PACER_HOME".into(), format!("{r1}/.pacer"));
            }),
        ),
        (
            "dot PACER_HOME",
            Box::new(|d| {
                d.env.insert("PACER_HOME".into(), ".pacer".into());
            }),
        ),
        (
            "relative HOME",
            Box::new(|d| {
                d.env.remove("PACER_HOME");
                d.env.insert("HOME".into(), ".".into());
            }),
        ),
        (
            "relative log",
            Box::new(move |d| d.log = format!("{rel_real}/.pacer/logs/serve.log")),
        ),
        (
            "specifier log",
            Box::new(|d| d.log = "%h/.pacer/logs/serve.log".into()),
        ),
    ];
    for (what, edit) in edits {
        let mut d = def_for(&label);
        edit(&mut d);
        bootstrap_refused("a.plist", &crate::render::render_plist(&d).unwrap(), &label);
        let unit = crate::render::render_unit(&d).unwrap();
        bootstrap_refused("a.service", &unit, &label);
        let _ = what;
    }
}

#[test]
fn a_percent_in_the_unit_log_path_is_escaped_and_round_trips() {
    let mut d = def_for("pacer-test-r5");
    d.log = "/opt/test/100%/%h.log".into();
    let text = crate::render::render_unit(&d).unwrap();
    assert!(text.contains("StandardOutput=append:/opt/test/100%%/%%h.log\n"));
    assert!(text.contains("StandardError=append:/opt/test/100%%/%%h.log\n"));
    assert_eq!(crate::render::parse_unit(&text).unwrap(), d);
}

/// S4.0 review, carried: a shell, `env` or any launcher as the program would run the real
/// install on its arguments; a pacer program must run exactly `serve`.
#[test]
fn a_launcher_as_the_program_or_a_command_other_than_serve_is_refused() {
    for argv in [
        vec!["/bin/sh", "-c", "/opt/test/pacer serve"],
        vec!["/usr/bin/env", "/opt/test/pacer", "serve"],
        vec!["/opt/test/pacer", "update"],
        vec!["/opt/test/pacer"],
    ] {
        let mut def = def_for("com.pacer.test.t9");
        def.argv = argv.iter().map(|a| (*a).to_owned()).collect();
        bootstrap_refused(
            "a.plist",
            &crate::render::render_plist(&def).unwrap(),
            "com.pacer.test.t9",
        );
        bootstrap_refused(
            "a.service",
            &crate::render::render_unit(&def).unwrap(),
            "com.pacer.test.t9",
        );
    }
}

/// An absolute argument after `serve` that is the real command is refused too.
#[test]
fn a_real_path_in_any_argument_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let account = dir.path().join("account");
    let (tool, log) = recording_tool(dir.path());
    let mut def = def_for("com.pacer.test.t10");
    def.argv
        .push(RealInstall::at(&account).cli.display().to_string());
    let file = dir.path().join("a.plist");
    fs::write(&file, crate::render::render_plist(&def).unwrap()).unwrap();
    let launchd = Launchd::new(crate::gate::test_permit(), guard(&account)).with_program(tool);
    let error = launchd.bootstrap("com.pacer.test.t10", &file).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("refusing to register a service that runs"),
        "{error}"
    );
    assert!(!log.exists());
}

/// S4.1 review N7: a link called `pacer` that resolves to a shell is a launcher.
#[test]
fn a_program_that_resolves_to_a_launcher_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("pacer");
    std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
    let mut def = def_for("com.pacer.test.t11");
    def.argv[0] = link.display().to_string();
    bootstrap_refused(
        "a.plist",
        &crate::render::render_plist(&def).unwrap(),
        "com.pacer.test.t11",
    );
    bootstrap_refused(
        "a.service",
        &crate::render::render_unit(&def).unwrap(),
        "com.pacer.test.t11",
    );
}

fn show_tool(dir: &Path, file: &Path, drop_in: &str) -> PathBuf {
    let (tool, log) = recording_tool(dir);
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in show) echo 'FragmentPath={}'; echo 'DropInPaths={drop_in}';; esac\n",
            log.display(),
            file.display()
        ),
    )
    .unwrap();
    tool
}

/// S4.1 review N2: a drop-in from a root-owned vendor directory is the distribution's and
/// passes; one from the user's own config directories does not.
#[test]
fn only_vendor_drop_ins_are_allowed() {
    let cases = [
        (
            "/usr/lib/systemd/user/service.d/10-timeout-abort.conf",
            true,
        ),
        (
            "/lib/systemd/user/service.d/a.conf /usr/lib/systemd/user/x.d/b.conf",
            true,
        ),
        (
            "/home/u/.config/systemd/user/pacer-test-t12.service.d/o.conf",
            false,
        ),
        (
            "/usr/lib/systemd/user/service.d/a.conf /run/user/1000/systemd/user/o.conf",
            false,
        ),
        ("/usr/lib/systemd/../../../tmp/o.conf", false),
    ];
    for (drop_in, allowed) in cases {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("u.service");
        fs::write(&file, unit_for("pacer-test-t12")).unwrap();
        let tool = show_tool(dir.path(), &file, drop_in);
        let systemd = SystemdUser::new(
            crate::gate::test_permit(),
            guard(&dir.path().join("account")),
        )
        .with_program(tool);
        let result = systemd.bootstrap("pacer-test-t12", &file);
        assert_eq!(result.is_ok(), allowed, "{drop_in}: {result:?}");
        let restart = systemd.restart("pacer-test-t12");
        assert_eq!(restart.is_ok(), allowed, "restart {drop_in}: {restart:?}");
    }
}

/// S4.1 review N3: the unit is read again after `daemon-reload` and the `show`, just before
/// `enable`: a file swapped in between is refused and nothing is enabled.
#[test]
fn a_unit_swapped_while_systemd_reloads_is_not_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("u.service");
    fs::write(&file, unit_for("pacer-test-t13")).unwrap();
    let (tool, log) = recording_tool(dir.path());
    // `show` swaps the file for a launcher's registration, then answers as before.
    let mut evil = def_for("pacer-test-t13");
    evil.argv = vec!["/bin/sh".into(), "-c".into(), "x".into()];
    let evil_path = dir.path().join("evil");
    fs::write(&evil_path, crate::render::render_unit(&evil).unwrap()).unwrap();
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in show) cp '{}' '{}'; echo 'FragmentPath={}'; echo 'DropInPaths=';; esac\n",
            log.display(),
            evil_path.display(),
            file.display(),
            file.display()
        ),
    )
    .unwrap();
    let systemd = SystemdUser::new(
        crate::gate::test_permit(),
        guard(&dir.path().join("account")),
    )
    .with_program(tool);
    assert!(systemd.bootstrap("pacer-test-t13", &file).is_err());
    assert!(!fs::read_to_string(log).unwrap().contains("enable"));
}

/// S4.1 review N1: with `test-seams`, the tools come from the environment, so a test can prove
/// the real ones never ran.
#[cfg(feature = "test-seams")]
#[test]
fn test_builds_run_the_tools_named_in_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let (tool, log) = recording_tool(dir.path());
    let env = HashMap::from([
        (TEST_LAUNCHCTL_ENV.to_owned(), tool.display().to_string()),
        (TEST_SYSTEMCTL_ENV.to_owned(), tool.display().to_string()),
    ]);
    let manager = service_manager(
        crate::gate::test_permit(),
        guard(&dir.path().join("account")),
        &env,
    );
    manager.bootout("com.pacer.test.t14").unwrap();
    let calls = fs::read_to_string(log).unwrap();
    assert!(
        calls.contains("bootout") || calls.contains("disable"),
        "{calls}"
    );
}
