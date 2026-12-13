//! S4.1 scenarios: registering and controlling the login service, black-box through the CLI
//! and the `service.install` operation with the core off. Everything lives in the sandbox's
//! temp directory: its HOME, PACER_HOME, a stable `pacer` stand-in named by PACER_BIN, a unique
//! label and (with `test-seams`) a recording service manager standing in for launchctl and
//! systemctl. Recording `launchctl` and `systemctl` stubs sit first on the sandbox PATH; every
//! scenario ends by checking that neither ran.
#![allow(clippy::unwrap_used)]
#![cfg_attr(not(feature = "test-seams"), allow(dead_code, unused_imports))]
use pacer_acceptance::{Opts, Output, Sandbox, Service};
use pacer_install::render::{ServiceDef, render_plist, render_unit};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

struct World {
    sb: Sandbox,
    label: String,
    stable: PathBuf,
    root: PathBuf,
    tool_log: PathBuf,
    /// The recording manager acts as systemd (unit files), whatever this host is.
    systemd: bool,
}

fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn nonce() -> String {
    format!("{}{}", std::process::id(), line!())
}

fn world(test: &str) -> World {
    let mut sb = Sandbox::new(Opts::core_off());
    let base = sb.home().parent().unwrap().to_path_buf();
    // Only a `test-seams` build honours a test label; any other build has the real one, which the
    // guard refuses for these temporary roots.
    let label = match (cfg!(feature = "test-seams"), cfg!(target_os = "macos")) {
        (true, true) => format!("com.pacer.test.s41{test}{}", nonce()),
        (true, false) => format!("pacer-test-s41{test}{}", nonce()),
        (false, true) => "com.pacer.serve".to_owned(),
        (false, false) => "pacer-serve".to_owned(),
    };
    let stable = base.join("stable/pacer");
    script(&stable, "#!/bin/sh\nexit 0\n");
    let tool_log = base.join("manager-tool.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 1\n",
                tool_log.display()
            ),
        );
    }
    let root = base.join("svc");
    // The service-manager tools themselves, for builds that honour these: recording stubs, so
    // the log proves the real ones were never reached.
    for (env, tool) in [
        ("PACER_TEST_LAUNCHCTL", "launchctl"),
        ("PACER_TEST_SYSTEMCTL", "systemctl"),
    ] {
        let path = base.join("tools").join(tool);
        script(
            &path,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 1\n",
                tool_log.display()
            ),
        );
        sb.set_env(env, &path.display().to_string());
    }
    sb.set_env("PACER_TEST_SERVICE_LABEL", &label);
    sb.set_env("PACER_TEST_SERVICE_ROOT", &root.display().to_string());
    sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "800");
    sb.set_env("PACER_TEST_RELOAD_TIMING_MS", "50,50,50");
    sb.set_env("PACER_BIN", &stable.display().to_string());
    World {
        sb,
        label,
        stable,
        root,
        tool_log,
        systemd: false,
    }
}

impl World {
    fn plist(&self) -> bool {
        cfg!(target_os = "macos") && !self.systemd
    }

    fn systemd_mode(&mut self) {
        self.systemd = true;
        self.sb.set_env("PACER_TEST_SERVICE_KIND", "systemd");
    }

    fn registration(&self) -> PathBuf {
        if self.plist() {
            self.sb
                .home()
                .join(format!("Library/LaunchAgents/{}.plist", self.label))
        } else {
            self.sb
                .home()
                .join(format!(".config/systemd/user/{}.service", self.label))
        }
    }

    fn def(&self, exe: &Path, home: &Path, port: Option<u16>) -> ServiceDef {
        let mut env = BTreeMap::from([("PACER_HOME".to_owned(), home.display().to_string())]);
        if let Some(port) = port {
            env.insert("PACER_PORT".into(), port.to_string());
        }
        ServiceDef {
            label: self.label.clone(),
            argv: vec![exe.display().to_string(), "serve".into()],
            env,
            log: self
                .sb
                .pacer_home()
                .join("logs/serve.log")
                .display()
                .to_string(),
        }
    }

    /// An existing registration, as another installation (or an earlier install) left it.
    fn write_registration(&self, def: &ServiceDef) -> String {
        let text = if self.plist() {
            render_plist(def)
        } else {
            render_unit(def)
        }
        .unwrap();
        self.write_text(&text)
    }

    fn write_text(&self, text: &str) -> String {
        let file = self.registration();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        text.to_owned()
    }

    /// A registration as the TypeScript pacer wrote it: nothing this renderer would load as it
    /// is (other keys in a plist; no label line and quoted words in a unit).
    fn write_typescript_registration(&self, exe: &Path, port: u16) -> String {
        let home = self.sb.pacer_home().display().to_string();
        let log = format!("{home}/logs/serve.log");
        let user = self.sb.home().display().to_string();
        let exe = exe.display();
        let marker = pacer_install::render::MARKER;
        let text = if self.plist() {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- {marker} -->\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{}</string>\n<key>ProgramArguments</key><array><string>{exe}</string><string>serve</string></array>\n<key>EnvironmentVariables</key><dict><key>HOME</key><string>{user}</string><key>PATH</key><string>/usr/bin</string><key>PACER_HOME</key><string>{home}</string><key>PACER_PORT</key><string>{port}</string></dict>\n<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>\n<key>ThrottleInterval</key><integer>10</integer><key>ProcessType</key><string>Standard</string>\n<key>StandardOutPath</key><string>{log}</string><key>StandardErrorPath</key><string>{log}</string>\n</dict></plist>\n",
                self.label
            )
        } else {
            format!(
                "# {marker}\n[Unit]\nDescription=Pacer serve\n[Service]\nExecStart=\"{exe}\" \"serve\"\nEnvironment=\"HOME={user}\"\nEnvironment=\"PATH=/usr/bin\"\nEnvironment=\"PACER_HOME={home}\"\nEnvironment=\"PACER_PORT={port}\"\nRestart=always\nRestartSec=10\nKillMode=process\nStandardOutput=\"append:{log}\"\nStandardError=\"append:{log}\"\n[Install]\nWantedBy=default.target\n"
            )
        };
        self.write_text(&text)
    }

    /// The job is loaded in the recording manager, reporting `pid`.
    fn load(&self, pid: u32) {
        fs::create_dir_all(self.root.join("jobs")).unwrap();
        fs::write(
            self.root.join("jobs").join(format!("{}.json", self.label)),
            json!({"loaded": true, "running": true, "pid": pid, "file": self.registration()})
                .to_string(),
        )
        .unwrap();
    }

    fn loaded(&self) -> bool {
        self.root
            .join("jobs")
            .join(format!("{}.json", self.label))
            .exists()
    }

    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn fail_next(&self, op: &str) {
        fs::create_dir_all(self.root.join("fail")).unwrap();
        fs::write(self.root.join("fail").join(op), "").unwrap();
    }

    /// A running `pacer serve` that the recording manager reports as the job, and the CLI's
    /// `PACER_PORT` pointing at it.
    fn running_service(&mut self) -> Service {
        let service = self.sb.serve();
        fs::create_dir_all(&self.root).unwrap();
        fs::write(self.root.join("pid"), service.pid.to_string()).unwrap();
        self.sb.set_env("PACER_PORT", &service.port.to_string());
        service
    }

    fn status(&self) -> Value {
        let out = self.sb.cli(&["service", "status", "--json"]);
        assert_eq!(out.code, 0, "{out:?}");
        serde_json::from_str(&out.stdout).unwrap()
    }

    /// Neither launchctl nor systemctl ran, and nothing was written outside the sandbox.
    fn assert_no_tool_ran(&self) {
        let log = fs::read_to_string(&self.tool_log).unwrap_or_default();
        assert!(log.is_empty(), "a service manager tool ran: {log}");
    }
}

fn stderr_has(out: &Output, text: &str) {
    assert!(
        out.stderr.contains(text),
        "{text:?} not in {:?}",
        out.stderr
    );
}

#[cfg(feature = "test-seams")]
mod with_the_recording_service_manager {
    use super::*;

    #[test]
    fn s4_1_install_writes_the_registration_and_status_reports_installed_running_healthy() {
        let mut w = world("a");
        let service = w.running_service();
        assert_eq!(w.status()["installed"], false);
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert!(
            out.stdout.contains("installed pacer serve"),
            "{}",
            out.stdout
        );
        let text = fs::read_to_string(w.registration()).unwrap();
        let def = if w.plist() {
            pacer_install::render::parse_plist(&text)
        } else {
            pacer_install::render::parse_unit(&text)
        }
        .unwrap();
        assert_eq!(def.label, w.label);
        assert_eq!(
            def.argv,
            [w.stable.display().to_string(), "serve".to_owned()]
        );
        assert_eq!(def.env["HOME"], w.sb.home().display().to_string());
        assert_eq!(
            def.env["PACER_HOME"],
            w.sb.pacer_home().display().to_string()
        );
        assert!(def.env["PACER_PORT"].parse::<u16>().is_ok());
        assert!(
            def.env["PATH"].contains(&w.sb.home().join(".local/bin").display().to_string()),
            "{}",
            def.env["PATH"]
        );
        assert!(!def.env["PATH"].contains("arkcli"));
        assert_eq!(
            def.log,
            w.sb.pacer_home()
                .join("logs/serve.log")
                .display()
                .to_string()
        );
        let status = w.status();
        assert_eq!(status["installed"], true, "{status}");
        assert_eq!(status["loaded"], true, "{status}");
        assert_eq!(status["running"], true, "{status}");
        assert_eq!(status["healthy"], true, "{status}");
        assert_eq!(status["binaryMatches"], true, "{status}");
        assert_eq!(status["binaryPath"], w.stable.display().to_string());
        // The CLI owns the installation now.
        let owner: Value =
            serde_json::from_slice(&fs::read(w.sb.pacer_home().join("owner.json")).unwrap())
                .unwrap();
        assert_eq!(owner["owner"], "cli");
        assert_eq!(w.events(), [format!("bootstrap {}", w.label)]);
        // The `service.status` operation reads the same registration and manager.
        let reply = w.sb.http(&service, "service.status", json!({}));
        assert_eq!(reply.status, 200, "{}", reply.body);
        let result = reply.json()["result"].clone();
        assert_eq!(result["installed"], true);
        assert_eq!(result["running"], true);
        assert_eq!(result["pid"], service.pid);
        // The plain form and `logs`.
        let plain = w.sb.cli(&["service", "status"]);
        assert!(
            plain
                .stdout
                .contains("installed: true; loaded: true; running: true; healthy: true"),
            "{}",
            plain.stdout
        );
        assert_eq!(w.sb.cli(&["service", "logs"]).code, 1);
        fs::create_dir_all(w.sb.pacer_home().join("logs")).unwrap();
        fs::write(w.sb.pacer_home().join("logs/serve.log"), "a\nb\nc\n").unwrap();
        assert_eq!(
            w.sb.cli(&["service", "logs", "-n", "2"]).stdout.trim(),
            "b\nc"
        );
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_another_owner_blocks_install_until_replace() {
        let mut w = world("b");
        let _service = w.running_service();
        let other = w.sb.home().parent().unwrap().join("other-home");
        let before = w.write_registration(&w.def(&w.stable, &other, Some(5555)));
        w.load(1);
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(&out, "Another pacer (PACER_HOME ");
        stderr_has(
            &out,
            &format!("{}, port 5555) owns the login service", other.display()),
        );
        stderr_has(&out, "--replace");
        assert_eq!(
            fs::read_to_string(w.registration()).unwrap(),
            before,
            "unchanged"
        );
        assert!(w.events().is_empty(), "{:?}", w.events());
        let out = w.sb.cli(&["service", "install", "--replace"]);
        assert_eq!(out.code, 0, "{out:?}");
        let text = fs::read_to_string(w.registration()).unwrap();
        assert!(
            text.contains(&w.sb.pacer_home().display().to_string()),
            "{text}"
        );
        assert_eq!(
            w.events(),
            [
                format!("bootout {}", w.label),
                format!("bootstrap {}", w.label)
            ]
        );
        // A reinstall by the same home and port needs no --replace.
        assert_eq!(w.sb.cli(&["service", "install"]).code, 0);
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_a_failed_bootstrap_restores_the_old_file_and_the_old_job() {
        let mut w = world("c");
        let service = w.running_service();
        let old = w.write_registration(&w.def(
            &w.sb.home().join("old/pacer"),
            &w.sb.pacer_home(),
            Some(service.port),
        ));
        w.load(7);
        w.fail_next("bootstrap");
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(&out, "could not register the service");
        assert_eq!(fs::read_to_string(w.registration()).unwrap(), old);
        assert!(w.loaded(), "the old job is loaded again");
        let events = w.events();
        assert_eq!(
            events.last().unwrap(),
            &format!("bootstrap {}", w.label),
            "{events:?}"
        );
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_a_service_that_never_gets_healthy_is_rolled_back_and_the_error_names_the_log() {
        let mut w = world("d");
        // Nothing answers on the port.
        w.sb.set_env("PACER_PORT", "1");
        let old = w.write_registration(&w.def(
            &w.sb.home().join("old/pacer"),
            &w.sb.pacer_home(),
            Some(1),
        ));
        w.load(7);
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(
            &out,
            &w.sb
                .pacer_home()
                .join("logs/serve.log")
                .display()
                .to_string(),
        );
        assert_eq!(
            fs::read_to_string(w.registration()).unwrap(),
            old,
            "the old file is back"
        );
        assert!(w.loaded(), "and the old job");
        // With no earlier registration the failed install leaves nothing behind.
        fs::remove_file(w.registration()).unwrap();
        fs::remove_file(w.root.join("jobs").join(format!("{}.json", w.label))).unwrap();
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{out:?}");
        assert!(!w.registration().exists());
        assert!(!w.loaded());
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_uninstall_removes_a_pacer_registration_and_refuses_any_other_file() {
        let mut w = world("e");
        let _service = w.running_service();
        assert_eq!(w.sb.cli(&["service", "install"]).code, 0);
        let out = w.sb.cli(&["service", "uninstall"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert!(!w.registration().exists());
        assert!(!w.loaded());
        let file = w.registration();
        fs::write(&file, "somebody else's job").unwrap();
        let out = w.sb.cli(&["service", "uninstall"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(&out, "refusing to remove unrecognized service file");
        assert_eq!(fs::read_to_string(&file).unwrap(), "somebody else's job");
        // And install never overwrites it.
        let out = w.sb.cli(&["service", "install", "--replace"]);
        assert_eq!(out.code, 1, "{out:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "somebody else's job");
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_restart_asks_the_manager() {
        let mut w = world("f");
        let _service = w.running_service();
        assert_eq!(w.sb.cli(&["service", "install"]).code, 0);
        let out = w.sb.cli(&["service", "restart"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains("restarted pacer serve"));
        assert_eq!(w.events().last().unwrap(), &format!("restart {}", w.label));
        w.fail_next("restart");
        assert_eq!(w.sb.cli(&["service", "restart"]).code, 1);
        w.assert_no_tool_ran();
    }

    /// Install requested through the operation from inside the running service: the reply
    /// returns, the service's own binary re-executes as `_service-reload`, the job restarts
    /// under the new registration and status is healthy afterwards.
    #[test]
    fn s4_1_install_through_the_operation_from_inside_the_service_reloads_it_after_the_reply() {
        install_from_inside(false);
    }

    /// The same on a systemd host: its `bootout` is `disable --now`, which would stop the
    /// service itself, so the detached helper does it here too.
    #[test]
    fn s4_1_install_from_inside_a_systemd_unit_is_left_to_the_helper_too() {
        install_from_inside(true);
    }

    fn install_from_inside(systemd: bool) {
        let mut w = world(if systemd { "gs" } else { "g" });
        if systemd {
            w.systemd_mode();
        }
        let service = w.running_service();
        let old = w.write_registration(&w.def(
            &w.sb.home().join("old/pacer"),
            &w.sb.pacer_home(),
            Some(service.port),
        ));
        // The job is the running service itself.
        w.load(service.pid);
        let reply =
            w.sb.http(&service, "service.install", json!({"consent": true}));
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(
            reply.json()["result"],
            json!({"installed": true, "running": true, "restarting": true})
        );
        let new = fs::read_to_string(w.registration()).unwrap();
        assert_ne!(new, old);
        assert!(new.contains(&w.stable.display().to_string()), "{new}");
        let label = w.label.clone();
        let done = w.sb.wait_until(Duration::from_secs(20), || {
            let events = w.events();
            events.contains(&format!("bootout {label}"))
                && events.contains(&format!("bootstrap {label}"))
        });
        assert!(done, "the reload helper never ran: {:?}", w.events());
        // The copy of the old registration is gone once the new one stayed running.
        let backups = w.sb.pacer_home().join("backups/service");
        let gone = w.sb.wait_until(Duration::from_secs(10), || {
            fs::read_dir(&backups)
                .map(|d| {
                    d.flatten()
                        .all(|e| !e.file_name().to_string_lossy().contains(".reload-"))
                })
                .unwrap_or(true)
        });
        assert!(gone);
        let status = w.status();
        assert_eq!(status["healthy"], true, "{status}");
        assert_eq!(status["binaryPath"], w.stable.display().to_string());
        // A consent-less call is refused before anything is written.
        let reply = w.sb.http(&service, "service.install", json!({}));
        assert_ne!(reply.status, 200);
        w.assert_no_tool_ran();
    }

    /// The old registration was written by the TypeScript pacer: this renderer would not load it
    /// as it is. A failed install puts it back re-rendered, and the old job runs again.
    fn typescript_registration_comes_back(systemd: bool, unhealthy: bool) {
        let mut w = world(match (systemd, unhealthy) {
            (false, false) => "ta",
            (true, false) => "tb",
            (false, true) => "tc",
            (true, true) => "td",
        });
        if systemd {
            w.systemd_mode();
        }
        let service = w.running_service();
        let mut port = service.port;
        if unhealthy {
            // Nothing answers on the port.
            port = 1;
            w.sb.set_env("PACER_PORT", "1");
        } else {
            w.fail_next("bootstrap");
        }
        let old_exe = w.sb.home().join("old/pacer");
        let ts = w.write_typescript_registration(&old_exe, port);
        w.load(7);
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(&out, "the previous service was started again");
        assert!(w.loaded(), "the old job is running again");
        let events = w.events();
        assert_eq!(
            events.last().unwrap(),
            &format!("bootstrap {}", w.label),
            "{events:?}"
        );
        let text = fs::read_to_string(w.registration()).unwrap();
        assert_ne!(text, ts, "restored as this renderer's copy");
        let again = if w.plist() {
            pacer_install::render::parse_plist(&text).and_then(|d| render_plist(&d))
        } else {
            pacer_install::render::parse_unit(&text).and_then(|d| render_unit(&d))
        };
        assert_eq!(again.unwrap(), text);
        assert!(text.contains(&old_exe.display().to_string()), "{text}");
        let backups = w.sb.pacer_home().join("backups/service");
        let kept: Vec<String> = fs::read_dir(backups)
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        assert_eq!(kept, [ts], "the backup is the original, byte for byte");
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_a_typescript_plist_or_unit_is_restored_when_the_bootstrap_fails() {
        typescript_registration_comes_back(false, false);
        typescript_registration_comes_back(true, false);
    }

    #[test]
    fn s4_1_a_typescript_plist_or_unit_is_restored_when_the_new_service_is_unhealthy() {
        typescript_registration_comes_back(false, true);
        typescript_registration_comes_back(true, true);
    }

    #[test]
    fn s4_1_replace_over_a_loaded_job_without_a_file_is_refused_and_touches_nothing() {
        let mut w = world("o");
        let _service = w.running_service();
        w.load(9);
        let out = w.sb.cli(&["service", "install", "--replace"]);
        assert_eq!(out.code, 1, "{out:?}");
        stderr_has(&out, "could not put it back");
        assert!(w.events().is_empty());
        assert!(!w.registration().exists());
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_1_a_desktop_owner_defers_install_and_uninstall_before_the_manager_is_asked() {
        let mut w = world("h");
        let _service = w.running_service();
        fs::create_dir_all(w.sb.pacer_home()).unwrap();
        fs::write(
            w.sb.pacer_home().join("owner.json"),
            r#"{"schema":1,"owner":"desktop","executable":"/nonexistent/Contents/Resources/pacer","at":1}"#,
        )
        .unwrap();
        for args in [["service", "install"], ["service", "uninstall"]] {
            let out = w.sb.cli(&args);
            assert_eq!(out.code, 2, "{out:?}");
            stderr_has(&out, "pacer is managed by the pacer app");
        }
        // Restart, status and logs are not deferred.
        assert_ne!(w.sb.cli(&["service", "status"]).code, 2);
        assert!(w.events().is_empty());
        w.assert_no_tool_ran();
    }
}

/// Without a recording manager (a plain build, or no `PACER_TEST_SERVICE_ROOT`) a development
/// binary gets the refusing manager: nothing is registered and no tool runs.
#[test]
fn s4_1_a_development_binary_without_pacer_bin_is_refused() {
    let mut w = world("i");
    w.sb.unset_env("PACER_BIN");
    let out = w.sb.cli(&["service", "install"]);
    assert_eq!(out.code, 1, "{out:?}");
    stderr_has(&out, "Refusing development service command");
    stderr_has(&out, "PACER_BIN");
    assert!(!w.registration().exists());
    assert!(!w.sb.pacer_home().join("owner.json").exists());
    w.assert_no_tool_ran();
}

/// `PACER_BIN` may not name a development build, directly or through a link, nor a link to a
/// shell, whatever the manager.
#[test]
fn s4_1_pacer_bin_naming_a_development_build_or_a_launcher_is_refused() {
    let mut w = world("p");
    let base = w.sb.home().parent().unwrap().to_path_buf();
    let dev = base.join("checkout/target/debug/pacer");
    script(&dev, "#!/bin/sh\nexit 0\n");
    fs::create_dir_all(base.join("links")).unwrap();
    let link = base.join("links/pacer");
    std::os::unix::fs::symlink(&dev, &link).unwrap();
    let launcher = base.join("links/pacer-sh");
    std::os::unix::fs::symlink("/bin/sh", &launcher).unwrap();
    for (bin, why) in [
        (&dev, "development build"),
        (&link, "development build"),
        (&launcher, "not a pacer executable"),
    ] {
        w.sb.set_env("PACER_BIN", &bin.display().to_string());
        let out = w.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 1, "{bin:?}: {out:?}");
        stderr_has(&out, why);
        assert!(!w.registration().exists(), "{bin:?}");
        assert!(!w.sb.pacer_home().join("owner.json").exists());
    }
    w.assert_no_tool_ran();
}

#[test]
fn s4_1_a_uninstall_of_a_file_without_the_marker_refuses_and_keeps_it() {
    let w = world("j");
    let file = w.registration();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "somebody else's job").unwrap();
    let out = w.sb.cli(&["service", "uninstall"]);
    assert_eq!(out.code, 1, "{out:?}");
    stderr_has(&out, "refusing to remove unrecognized service file");
    assert_eq!(fs::read_to_string(&file).unwrap(), "somebody else's job");
    w.assert_no_tool_ran();
}

#[test]
fn s4_1_the_usage_is_strict_and_a_delegated_task_cannot_change_the_service() {
    let mut w = world("k");
    for args in [
        vec!["service"],
        vec!["service", "frob"],
        vec!["service", "install", "--nope"],
        vec!["service", "status", "--yaml"],
        vec!["service", "logs", "-n", "x"],
    ] {
        let out = w.sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
        stderr_has(&out, "usage: pacer service install");
    }
    w.sb.set_env("PACER_ROLE", "executor");
    for sub in ["install", "uninstall", "restart"] {
        let out = w.sb.cli(&["service", sub]);
        assert_eq!(out.code, 2, "{sub}: {out:?}");
        stderr_has(&out, "upgrades are not allowed from a delegated task");
    }
    let out = w.sb.cli(&["_service-reload", "x", "/y"]);
    assert_eq!(out.code, 2, "{out:?}");
    stderr_has(&out, "upgrades are not allowed from a delegated task");
    assert!(!w.registration().exists());
    w.assert_no_tool_ran();
}

/// A development binary acting on the service gets no real manager: asking for the status
/// is refused, and no `launchctl` or `systemctl` runs.
#[cfg(not(feature = "test-seams"))]
#[test]
fn s4_1_without_the_recording_manager_a_development_binary_cannot_reach_a_manager() {
    let w = world("l");
    let out = w.sb.cli(&["service", "status"]);
    assert_eq!(out.code, 1, "{out:?}");
    stderr_has(&out, "refusing to query a service");
    let out = w.sb.cli(&["service", "install"]);
    assert_eq!(out.code, 1, "{out:?}");
    stderr_has(&out, "refusing to register the service");
    assert!(!w.registration().exists());
    w.assert_no_tool_ran();
}
