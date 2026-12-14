//! S4.7: native single-binary update, only disposable copies and file feeds.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const VERSION: &str = "99.0.0";
const WAIT: Duration = Duration::from_secs(30);
const LABEL: &str = "com.pacer.test.binary-update";
fn world() -> (Sandbox, PathBuf, PathBuf) {
    let mut sb = Sandbox::new(Opts::core_off());
    let install = sb.use_install_copy();
    // Fixture identity is the only desktop identity ever placed in a test HOME.
    let bundle = sb.scratch("applications").join("fixture.app/Contents");
    fs::create_dir_all(bundle.join("Resources")).unwrap();
    fs::write(bundle.join("Info.plist"),"<plist><dict><key>CFBundleIdentifier</key><string>dev.pacer.desktop.fixture</string></dict></plist>").unwrap();
    let manager = sb.scratch("manager");
    fs::create_dir_all(manager.join("jobs")).unwrap();
    fs::write(
        manager.join(format!("jobs/{LABEL}.json")),
        json!({"loaded":true,"running":true,"pid":123,"file":"fixture.plist"}).to_string(),
    )
    .unwrap();
    let def = pacer_install::render::ServiceDef {
        label: LABEL.into(),
        argv: vec![install.to_string_lossy().into_owned(), "serve".into()],
        env: Default::default(),
        log: sb
            .scratch("logs")
            .join("serve.log")
            .to_string_lossy()
            .into_owned(),
    };
    let plist = sb
        .home()
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    fs::create_dir_all(plist.parent().unwrap()).unwrap();
    fs::write(plist, pacer_install::render::render_plist(&def).unwrap()).unwrap();
    let unit = sb
        .home()
        .join(".config/systemd/user")
        .join(format!("{LABEL}.service"));
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    fs::write(unit, pacer_install::render::render_unit(&def).unwrap()).unwrap();
    sb.set_env("PACER_BIN", install.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_ROOT", manager.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_LABEL", LABEL);
    sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
    sb.set_env("PACER_NO_UPDATE_CHECK", "0");
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "50");
    for tool in [
        "claude",
        "codex",
        "opencode",
        "cursor-agent",
        "launchctl",
        "systemctl",
        "codesign",
        "security",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    let feed = sb.scratch("feed");
    sb.set_env("PACER_RELEASE_BASE", &format!("file://{}", feed.display()));
    (sb, install, manager)
}
fn body(sb: &Sandbox, version: &str) -> Vec<u8> {
    format!("#!/bin/sh\ncase \"$1\" in\n--version) echo pacer {version};;\nintegrations) echo refresh >> '{}'; echo '[{{\"target\":\"fixture\",\"state\":\"refreshed\"}}]' ;;\n*) exit 97;;\nesac\n", sb.scratch("observed").join("refresh").display()).into_bytes()
}
fn feed(sb: &Sandbox, bytes: &[u8], fault: &str) {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let file = format!("pacer-{os}-{arch}");
    let hash = format!("{:x}", Sha256::digest(bytes));
    let root = sb.scratch("feed");
    fs::write(
        root.join("latest.json"),
        json!({"version":VERSION}).to_string(),
    )
    .unwrap();
    let dir = root.join(VERSION);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("manifest.json"),json!({"version":VERSION,"assets":[{"os":os,"arch":arch,"file":file,"sha256":hash,"size":bytes.len()+usize::from(fault=="size")}]}).to_string()).unwrap();
    fs::write(
        dir.join("SHA256SUMS"),
        format!(
            "{}  {file}\n",
            if fault == "sums" {
                "0".repeat(64)
            } else {
                hash
            }
        ),
    )
    .unwrap();
    let mut downloaded = bytes.to_vec();
    if fault == "hash" {
        let at = downloaded.windows(5).position(|w| w == b"pacer").unwrap();
        downloaded[at] = b'P';
    }
    fs::write(dir.join(file), downloaded).unwrap();
}
fn job(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let r = sb.http(service, "job.get", json!({"id":id}));
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"].clone()
}
fn start(sb: &Sandbox, service: &Service) -> Value {
    let r = sb.http(service, "update.apply", json!({}));
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"]["job"].clone()
}
// A panic must not leave the independently grouped updater behind. Only the pid returned
// by the job this fixture started is owned. A settled job's pid is never signalled.
struct UpdateGuard {
    home: PathBuf,
    id: String,
}
impl Drop for UpdateGuard {
    fn drop(&mut self) {
        let file = self
            .home
            .join("state/jobs")
            .join(format!("{}.json", self.id));
        let j: Value = fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if j["state"] == "running"
            && let Some(pid) = j["pid"]
                .as_i64()
                .and_then(|p| i32::try_from(p).ok())
                .filter(|p| *p > 0)
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}
fn own(sb: &Sandbox, j: &Value) -> UpdateGuard {
    UpdateGuard {
        home: sb.pacer_home(),
        id: j["id"].as_str().unwrap().into(),
    }
}
fn await_job(sb: &Sandbox, service: &Service, id: &str) -> Value {
    assert!(
        sb.wait_until(WAIT, || job(sb, service, id)["state"] != "running"),
        "job never settled: {}",
        job(sb, service, id)
    );
    job(sb, service, id)
}
fn assert_old(path: &Path, old: &[u8]) {
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn cli_replaces_copy_keeps_backup_refreshes_and_restarts_fake() {
    let (sb, target, manager) = world();
    let old = fs::read(&target).unwrap();
    feed(&sb, &body(&sb, VERSION), "");
    let r = sb.cli(&["update"]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.contains(&format!(" -> {VERSION}")), "{r:?}");
    assert_eq!(fs::read(target.with_extension("bak")).unwrap(), old);
    let version = sb.run_on_path(target.to_str().unwrap(), &["--version"]);
    assert_eq!(version.stdout.trim(), format!("pacer {VERSION}"));
    assert_eq!(
        fs::read(sb.pacer_home().join("setup-health.required")).unwrap(),
        b"1\n"
    );
    assert!(sb.scratch("observed").join("refresh").exists());
    assert!(
        fs::read_to_string(manager.join("events.log"))
            .unwrap()
            .contains(&format!("restart {LABEL}"))
    );
    assert!(!sb.marker_present());
}

#[test]
fn flags_check_target_base_and_skip_effects() {
    let (sb, target, manager) = world();
    let old = fs::read(&target).unwrap();
    feed(&sb, &body(&sb, VERSION), "");
    let r = sb.cli(&["update", "--check", "--json"]);
    assert_eq!(r.code, 0, "{r:?}");
    let data: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(data["latest"], VERSION);
    assert_eq!(data["available"], true);
    let base = format!("file://{}", sb.scratch("feed").display());
    let owner = sb.pacer_home().join("owner.json");
    fs::write(&owner,json!({"schema":1,"owner":"desktop","executable":sb.scratch("applications").join("fixture.app/Contents/Resources/pacer"),"at":123}).to_string()).unwrap();
    let check = sb.cli(&["update", "--check", "--to", VERSION, "--base", &base]);
    assert_eq!(check.code, 0, "{check:?}");
    assert!(check.stdout.contains("update available:"));
    assert!(!check.stdout.contains("managed by"), "{check:?}");
    assert!(check.stdout.contains("run: pacer update --to"), "{check:?}");
    fs::remove_file(owner).unwrap();
    assert_old(&target, &old);
    for args in [
        ["update", "--to", "--check"].as_slice(),
        ["update", "--json"].as_slice(),
        ["update", "--force"].as_slice(),
    ] {
        assert_eq!(sb.cli(args).code, 2);
    }
    let r = sb.cli(&[
        "update",
        "--to",
        VERSION,
        "--base",
        &base,
        "--no-restart",
        "--no-reinstall",
    ]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(!manager.join("events.log").exists());
    assert!(!sb.scratch("observed").join("refresh").exists());
}

#[test]
fn integrity_and_smoke_failures_leave_old_binary_and_backup_intact() {
    for fault in ["sums", "hash", "size", "smoke", "version"] {
        let (sb, target, manager) = world();
        let old = fs::read(&target).unwrap();
        fs::write(target.with_extension("bak"), b"older backup").unwrap();
        let bytes = if fault == "smoke" {
            b"#!/bin/sh\nexit 1\n".to_vec()
        } else {
            body(
                &sb,
                if fault == "version" {
                    "88.0.0"
                } else {
                    VERSION
                },
            )
        };
        feed(&sb, &bytes, fault);
        let r = sb.cli(&["update"]);
        assert_eq!(r.code, 1, "{fault}: {r:?}");
        assert_old(&target, &old);
        assert_eq!(
            fs::read(target.with_extension("bak")).unwrap(),
            b"older backup"
        );
        assert!(!manager.join("events.log").exists());
        assert_eq!(
            sb.run_on_path(target.to_str().unwrap(), &["--version"])
                .code,
            0
        );
    }
}

#[test]
fn managed_and_delegated_callers_refuse_before_feed_or_write() {
    for kind in ["npm", "homebrew", "desktop", "executor"] {
        let (mut sb, target, manager) = world();
        let old = fs::read(&target).unwrap();
        match kind {
            "npm"=>sb.set_env("PACER_INSTALL_METHOD","npm"),
            "homebrew"=>sb.set_env("HOMEBREW_PREFIX",target.parent().unwrap().to_str().unwrap()),
            "executor"=>sb.set_env("PACER_ROLE","executor"),
            _=>fs::write(sb.pacer_home().join("owner.json"),json!({"schema":1,"owner":"desktop","executable":sb.scratch("applications").join("fixture.app/Contents/Resources/pacer"),"at":123}).to_string()).unwrap(),
        }
        let r = sb.cli(&["update"]);
        assert_eq!(r.code, 2, "{kind}: {r:?}");
        assert!(
            r.stderr.contains(match kind {
                "npm" => "npm install -g",
                "homebrew" => "brew upgrade pacer",
                "executor" => "upgrades are not allowed",
                _ => "managed by the pacer app",
            }),
            "{r:?}"
        );
        assert_old(&target, &old);
        assert!(!manager.join("events.log").exists());
    }
}

#[test]
fn helper_refuses_protected_target_even_with_forged_job() {
    let (sb, _, _) = world();
    let account = pacer_install::guard::RealInstall::of_account().unwrap();
    for p in [
        &account.cli,
        &account.core,
        &account.pacer_home,
        &account.app.join("Contents/Resources/pacer"),
    ] {
        let r = sb.cli(&["_update-apply", "forged", p.to_str().unwrap(), "1.0.0"]);
        assert_eq!(r.code, 1, "{r:?}");
        assert!(r.stderr.contains("real pacer install"), "{r:?}");
    }
    let link = sb.scratch("links").join("pacer");
    std::os::unix::fs::symlink(&account.cli, &link).unwrap();
    let r = sb.cli(&["_update-apply", "forged", link.to_str().unwrap(), "1.0.0"]);
    assert!(r.stderr.contains("real pacer install"), "{r:?}");
}

fn pause(sb: &mut Sandbox) {
    sb.set_env("PACER_TEST_UPDATE_STOP_AFTER_STAGE", "1");
    fs::write(sb.pacer_home().join(".test-update-stop-after-stage"), "1").unwrap();
}
fn staged(sb: &Sandbox, target: &Path) {
    assert!(sb.wait_until(WAIT, || target.parent().unwrap().join("staged").exists()));
}

#[test]
fn kill_after_staging_preserves_old_and_existing_backup_then_retry_succeeds() {
    let (mut sb, target, _) = world();
    let old = fs::read(&target).unwrap();
    feed(&sb, &body(&sb, VERSION), "");
    pause(&mut sb);
    fs::write(target.with_extension("bak"), b"older backup").unwrap();
    let service = sb.serve();
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let id = j["id"].as_str().unwrap();
    staged(&sb, &target);
    let pid = job(&sb, &service, id)["pid"].as_i64().unwrap() as i32;
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    assert!(sb.wait_until(WAIT, || matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    )));
    assert_old(&target, &old);
    assert_eq!(
        fs::read(target.with_extension("bak")).unwrap(),
        b"older backup"
    );
    let retry = start(&sb, &service);
    let _retry = own(&sb, &retry);
    let next = retry["id"].as_str().unwrap();
    assert_ne!(id, next);
    let final_job = await_job(&sb, &service, next);
    assert_eq!(final_job["state"], "passed", "{final_job}");
    assert_eq!(fs::read(target.with_extension("bak")).unwrap(), old);
}

#[test]
fn detached_job_finishes_after_service_restart_and_reports_final_steps() {
    let (mut sb, target, _) = world();
    feed(&sb, &body(&sb, VERSION), "");
    pause(&mut sb);
    let mut service = sb.serve();
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let id = j["id"].as_str().unwrap();
    staged(&sb, &target);
    let duplicate = start(&sb, &service);
    assert_eq!(duplicate["id"], j["id"]);
    assert!(service.terminate(WAIT).is_some());
    let replacement = sb.serve();
    assert_eq!(job(&sb, &replacement, id)["state"], "running");
    fs::write(target.parent().unwrap().join("continue-update"), "1").unwrap();
    let final_job = await_job(&sb, &replacement, id);
    assert_eq!(final_job["state"], "passed", "{final_job}");
    for step in final_job["steps"].as_array().unwrap() {
        assert_eq!(step["state"], "passed", "{final_job}");
    }
    assert!(!sb.marker_present());
}

#[test]
fn running_attempt_survives_update_and_service_restart_without_relaunch() {
    use pacer_acceptance::stubs::claude::{Act, Scenario};
    let (mut sb, target, _) = world();
    fs::write(sb.pacer_home().join("strategy.yaml"),"planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    let scenario = Scenario {
        turns: vec![vec![
            Act::Sleep(12_000),
            Act::text("all done"),
            Act::ok("all done"),
        ]],
        ..Scenario::default()
    };
    let file = sb.scratch("agent").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("agent").join("starts");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script("claude",&format!("#!/bin/sh\ncase \"$*\" in\n*stream-json*) echo start >> '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n*) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",starts.display(),file.display(),env!("CARGO_BIN_EXE_pacer-stub-claude")));
    feed(&sb, &body(&sb, VERSION), "");
    pause(&mut sb);
    let mut service = sb.serve();
    let r = sb.http(
        &service,
        "task.delegate",
        json!({"goal":"write a fixture note","repo":sb.repo(),"difficulty":"simple","force":true}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let task = r.json()["result"]["task_id"].as_str().unwrap().to_owned();
    let protocol = sb
        .pacer_home()
        .join("runs")
        .join(&task)
        .join("1/protocol.jsonl");
    assert!(sb.wait_until(WAIT, || {
        fs::read_to_string(&protocol).is_ok_and(|s| s.contains("\"user\""))
    }));
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let id = j["id"].as_str().unwrap();
    staged(&sb, &target);
    assert!(service.terminate(WAIT).is_some());
    let replacement = sb.serve();
    let work = sb.http(&replacement, "service.work", json!({})).json();
    assert_eq!(work["result"]["counts"]["tasks"], 1, "{work}");
    sb.advance_clock(10.0);
    fs::write(target.parent().unwrap().join("continue-update"), "1").unwrap();
    let final_job = await_job(&sb, &replacement, id);
    assert_eq!(final_job["state"], "passed", "{final_job}");
    assert!(final_job["endedAt"].as_f64().unwrap() >= j["startedAt"].as_f64().unwrap() + 10.0);
    let restart = final_job["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Restart")
        .unwrap();
    assert_eq!(restart["state"], "skipped", "{final_job}");
    assert!(
        final_job
            .to_string()
            .contains("the restarted service did not pass its health check"),
        "{final_job}"
    );

    assert!(sb.wait_until(Duration::from_secs(60), || {
        sb.http(&replacement, "task.get", json!({"id":task})).json()["result"]["state"] == "done"
    }));
    assert_eq!(fs::read_to_string(starts).unwrap().lines().count(), 1);
}

#[test]
fn job_integrity_failure_is_persisted_and_visible_over_http_and_stdio() {
    let (sb, target, _) = world();
    let old = fs::read(&target).unwrap();
    feed(&sb, &body(&sb, VERSION), "hash");
    let service = sb.serve();
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let id = j["id"].as_str().unwrap();
    let final_job = await_job(&sb, &service, id);
    assert_eq!(final_job["state"], "failed", "{final_job}");
    assert!(
        final_job["error"]["message"]
            .as_str()
            .unwrap()
            .contains("checksum mismatch")
    );
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let observed = rpc.call("job.get", json!({"id":id}));
    assert_eq!(observed["result"]["state"], "failed", "{observed}");
    assert_old(&target, &old);
}

#[cfg(target_os = "macos")]
#[test]
fn new_file_preserves_downloaded_bytes_and_does_not_inherit_quarantine() {
    let (sb, target, _) = world();
    let bytes = body(&sb, VERSION);
    feed(&sb, &bytes, "");
    let asset = sb
        .scratch("feed")
        .join(VERSION)
        .join(if cfg!(target_arch = "aarch64") {
            "pacer-darwin-arm64"
        } else {
            "pacer-darwin-x64"
        });
    let marked = sb.run_on_path(
        "/usr/bin/xattr",
        &[
            "-w",
            "com.apple.quarantine",
            "0081;fixture;fixture;fixture",
            asset.to_str().unwrap(),
        ],
    );
    assert_eq!(marked.code, 0, "{marked:?}");
    let r = sb.cli(&["update", "--no-reinstall", "--no-restart"]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(
        fs::read(&target).unwrap(),
        bytes,
        "signing bytes must not change"
    );
    let attr = sb.run_on_path(
        "/usr/bin/xattr",
        &["-p", "com.apple.quarantine", target.to_str().unwrap()],
    );
    assert_ne!(attr.code, 0, "quarantine must not be copied: {attr:?}");
}

#[test]
fn desktop_reservation_refuses_job_and_job_lease_survives_service_restart() {
    let (mut sb, target, _) = world();
    feed(&sb, &body(&sb, VERSION), "");
    pause(&mut sb);
    let reservation = pacer_admission::reserve(&sb.pacer_home(), "tx-update-refusal", &[]).unwrap();
    assert!(reservation.reserved);
    let mut service = sb.serve();
    let refused = sb.http(&service, "update.apply", json!({}));
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(refused.json()["error"]["code"], "conflict");
    assert_eq!(
        refused.json()["error"]["hint"],
        "Wait for the update to finish or cancel the pending update."
    );
    assert!(
        refused
            .body
            .contains("Desktop update maintenance is reserved"),
        "{}",
        refused.body
    );
    pacer_admission::release(&sb.pacer_home(), "tx-update-refusal").unwrap();
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let id = j["id"].as_str().unwrap();
    staged(&sb, &target);
    let blocked = pacer_admission::reserve(&sb.pacer_home(), "tx-during-job", &[]).unwrap();
    assert!(!blocked.reserved, "{blocked:?}");
    assert!(service.terminate(WAIT).is_some());
    let replacement = sb.serve();
    let still = pacer_admission::reserve(&sb.pacer_home(), "tx-during-job", &[]).unwrap();
    assert!(!still.reserved, "{still:?}");
    fs::write(target.parent().unwrap().join("continue-update"), "1").unwrap();
    assert_eq!(await_job(&sb, &replacement, id)["state"], "passed");
    assert!(sb.wait_until(WAIT, || {
        pacer_admission::lease_count(&sb.pacer_home()).is_ok_and(|n| n == 0)
    }));
    let after = pacer_admission::reserve(&sb.pacer_home(), "tx-after-job", &[]).unwrap();
    assert!(after.reserved, "{after:?}");
    pacer_admission::release(&sb.pacer_home(), "tx-after-job").unwrap();
}

#[path = "update_binary/slow_feed.rs"]
mod slow_feed;
