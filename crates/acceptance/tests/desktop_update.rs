#![cfg(all(feature = "test-seams", target_os = "macos"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S4.11 scenarios: the core-off service runs the desktop update state machine natively.
//! Everything lives in the sandbox: the native socket under a private temporary root
//! (`PACER_TEST_SEAM_NATIVE_ROOT`), a fixture bundle in a temporary app directory whose
//! executables are the stub desktop and stub update helper (path pins stand in for code
//! signatures: `PACER_TEST_SEAM_NATIVE_APPS`), a service registration in the temporary `HOME`
//! under a unique test label, and a release feed served on 127.0.0.1. `HOME` and `PACER_HOME`
//! are temporary and `PACER_LOGIN_ENV=off`; `launchctl` and `systemctl` are recording stubs.
//! No real app, helper, service job or release host is touched.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_desktop_native::IDENTIFIERS;
use pacer_desktop_native::control::socket_path;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(30);

/// Kills the stub desktop when the scenario ends, however it ends.
struct Desktop(Child);
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct World {
    sb: Sandbox,
    _root: tempfile::TempDir,
    service: Service,
    socket: PathBuf,
    base: PathBuf,
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    }
}

fn executable(path: &Path, from: Option<&Path>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    match from {
        Some(source) => {
            fs::copy(source, path).unwrap();
        }
        None => fs::write(path, "#!/bin/sh\nexit 0\n").unwrap(),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A core-off service with the native channel seam and the update authority.
fn start() -> World {
    start_with_checks(true)
}

fn start_with_checks(checks: bool) -> World {
    let mut sb = Sandbox::new(Opts::core_off());
    // The sandbox opts out of update checks; these scenarios use the loopback feed only.
    sb.set_env("PACER_NO_UPDATE_CHECK", if checks { "0" } else { "1" });
    sb.set_env("PACER_RELEASE_BASE", "http://127.0.0.1:1");
    let base = sb.home().parent().unwrap().canonicalize().unwrap();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::set_permissions(sb.pacer_home(), fs::Permissions::from_mode(0o700)).unwrap();
    let stubs = sb.stubs_dir();
    for tool in ["launchctl", "systemctl"] {
        let path = stubs.join(tool);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\necho {tool} \"$@\" >> '{}/service-tool-calls'\nexit 1\n",
                stubs.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A short private root: a unix socket path must stay under 104 bytes.
    let root = tempfile::Builder::new()
        .prefix("pdu")
        .tempdir_in("/tmp")
        .unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root_path = root.path().canonicalize().unwrap();
    sb.set_env(
        "PACER_TEST_SEAM_NATIVE_ROOT",
        &root_path.display().to_string(),
    );
    sb.set_env("PACER_TEST_SEAM_NATIVE_APPS", &base.display().to_string());
    sb.set_env(
        "PACER_TEST_SERVICE_LABEL",
        &format!("dev.pacer.acceptance.{}", std::process::id()),
    );
    let service = sb.serve();
    let uid = nix::unistd::getuid().as_raw();
    let socket = socket_path(&root_path, &sb.pacer_home(), service.port, uid).unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(10), || socket.exists()),
        "the service bound no native socket: {}",
        serve_log(&sb)
    );
    World {
        sb,
        _root: root,
        service,
        socket,
        base,
    }
}

fn serve_log(sb: &Sandbox) -> String {
    let root = sb.home().parent().map(PathBuf::from).unwrap_or_default();
    let mut out = String::new();
    for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("stderr-serve")
        {
            out += &fs::read_to_string(entry.path()).unwrap_or_default();
        }
    }
    out
}

impl World {
    /// The fixture bundle (stub desktop, script CLI, stub helper) and a registration that
    /// makes the bundled CLI this service's managed executable.
    fn install_fixture(&self) -> PathBuf {
        let app = self.base.join("apps/Fixture.app");
        let release = json!({
            "schema": 1, "bundleId": IDENTIFIERS.app, "version": "1.0.0", "arch": arch(),
            "protocolMajors": [3], "admissionProtocol": 1, "rollbackCompatible": true,
            "nativeTransportAbi": 1,
        });
        fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        fs::write(
            app.join("Contents/Resources/pacer-release.json"),
            release.to_string(),
        )
        .unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{}</string><key>CFBundleShortVersionString</key><string>1.0.0</string><key>CFBundleExecutable</key><string>pacer</string></dict></plist>",
                IDENTIFIERS.app
            ),
        )
        .unwrap();
        executable(
            &app.join("Contents/MacOS/pacer"),
            Some(Path::new(env!("CARGO_BIN_EXE_pacer-stub-desktop"))),
        );
        executable(&app.join("Contents/Resources/pacer"), None);
        executable(
            &app.join("Contents/Resources/pacer-update-helper"),
            Some(Path::new(env!("CARGO_BIN_EXE_pacer-stub-update-helper"))),
        );
        let home = self.sb.home().canonicalize().unwrap();
        let pacer_home = self.sb.pacer_home().canonicalize().unwrap();
        let label = format!("dev.pacer.acceptance.{}", std::process::id());
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>serve</string></array>
  <key>EnvironmentVariables</key><dict>
    <key>HOME</key><string>{}</string>
    <key>PACER_HOME</key><string>{}</string>
    <key>PACER_PORT</key><string>{}</string>
  </dict>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
            app.join("Contents/Resources/pacer").display(),
            home.display(),
            pacer_home.display(),
            self.service.port
        );
        let agents = home.join("Library/LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join(format!("{label}.plist")), plist).unwrap();
        app
    }

    /// Starts the stub desktop from the bundle and returns it with its installation id.
    fn desktop(&self, app: &Path) -> (Desktop, String) {
        let out = self.base.join("installation-id");
        let child = Command::new(app.join("Contents/MacOS/pacer"))
            .arg(&self.socket)
            .arg(&out)
            .env_clear()
            .env("HOME", self.sb.home())
            .env("PACER_HOME", self.sb.pacer_home())
            .env("PACER_LOGIN_ENV", "off")
            .spawn()
            .unwrap();
        let desktop = Desktop(child);
        assert!(
            self.sb.wait_until(WAIT, || out.exists()),
            "the desktop was not admitted: {}",
            serve_log(&self.sb)
        );
        let id = fs::read_to_string(&out).unwrap();
        (desktop, id)
    }

    fn op(&self, op: &str, params: Value) -> (u16, Value) {
        let reply = self.sb.http(&self.service, op, params);
        (reply.status, reply.json())
    }

    fn wait_for(&self, id: &str, what: &str, mut done: impl FnMut(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        // The runtime learns of a new session on its next tick; until then it is unknown.
        let reached = self.sb.wait_until(WAIT, || {
            let (code, body) = self.op("desktop.update.status", json!({"installationId": id}));
            last = body.get("result").cloned().unwrap_or(body);
            code == 200 && done(&last)
        });
        assert!(reached, "{what}: {last}\n{}", serve_log(&self.sb));
        last
    }

    fn no_service_tool_calls(&self) {
        let log = self.sb.stubs_dir().join("service-tool-calls");
        assert!(
            !log.exists(),
            "a service tool was called: {:?}",
            fs::read_to_string(log)
        );
    }
}

/// A loopback release feed answering `GET /feed.json` with one candidate.
fn serve_feed(candidate: Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0_u8; 2048];
            let _ = stream.read(&mut buf);
            let body = candidate.to_string();
            let _ = write!(
                stream,
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    address
}

fn request(status: &Value, id: &str, request: &str) -> Value {
    json!({"installationId": id, "requestId": request, "expectRevision": status["revision"]})
}

fn actions(status: &Value) -> Vec<String> {
    status["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect()
}

#[test]
fn without_a_verified_desktop_every_update_op_is_unavailable() {
    let w = start();
    for (op, params) in [
        ("desktop.update.status", json!({"installationId": "inst-1"})),
        (
            "desktop.update.check",
            json!({"installationId": "inst-1", "requestId": "r-1", "expectRevision": 0}),
        ),
        (
            "desktop.update.restart",
            json!({"installationId": "inst-1", "requestId": "r-1", "expectRevision": 0, "version": "1.1.0"}),
        ),
    ] {
        let (code, body) = w.op(op, params);
        assert_ne!(code, 200, "{op}: {body}");
        assert_eq!(body["error"]["code"], "not_allowed", "{op}: {body}");
        assert_eq!(
            body["error"]["message"], "Verified desktop update connection is unavailable",
            "{op}: {body}"
        );
    }
    assert!(!w.sb.marker_present(), "the TypeScript core was started");
    w.no_service_tool_calls();
}

#[test]
fn a_fixture_desktop_checks_downloads_and_an_unproven_install_is_refused_before_hand_off() {
    let w = start();
    let app = w.install_fixture();
    let feed = serve_feed(json!({
        "version": "1.1.0", "arch": arch(), "sha256": "a".repeat(64), "signature": "fixture",
        "url": "https://updates.test/pacer-1.1.0.tar.gz", "protocolMajors": [3],
        "rollbackCompatible": true, "notes": "fixture release",
    }));
    fs::write(w.sb.pacer_home().join("stub-feed"), &feed).unwrap();
    let (_desktop, id) = w.desktop(&app);

    let idle = w.wait_for(&id, "the session never offered check", |s| {
        actions(s).contains(&"check".to_owned())
    });
    assert_eq!(idle["phase"], "idle", "{idle}");
    assert_eq!(idle["ownership"], "managed", "{idle}");
    assert_eq!(idle["current"], "1.0.0");

    assert_eq!(idle["autoDownload"], true, "{idle}");

    // The service may start its own check on a fresh session: a revision conflict then only
    // means it got there first.
    let (code, body) = w.op("desktop.update.check", request(&idle, &id, "check-1"));
    assert!(
        code == 200 || body["error"]["code"] == "conflict",
        "{code}: {body}"
    );
    // Automatic download follows a found candidate.
    let ready = w.wait_for(&id, "the candidate was never downloaded", |s| {
        s["target"] == "1.1.0"
            && s["phase"] == "ready"
            && actions(s).contains(&"restart".to_owned())
    });
    assert_eq!(ready["downloadedBytes"], 10, "{ready}");
    assert_eq!(ready["totalBytes"], 10, "{ready}");

    // The stub helper prepares no journal: the service must refuse to authorise the install,
    // record the failure before any hand-off and release the reservation.
    let mut restart = request(&ready, &id, "restart-1");
    restart["version"] = json!("1.1.0");
    let (code, body) = w.op("desktop.update.restart", restart);
    assert_eq!(code, 200, "{body}");
    let failed = w.wait_for(&id, "the refused install never settled", |s| {
        s["phase"] == "error"
    });
    // As in TypeScript the failed transaction id stays on the record; nothing was handed off.
    assert_eq!(failed["error"]["code"], "pre_handoff", "{failed}");
    assert!(failed["transactionId"].is_string(), "{failed}");
    // The admission reservation the install took is released.
    let db = rusqlite::Connection::open(w.sb.pacer_home().join("desktop-updates/admission.sqlite"))
        .unwrap();
    let state: String = db
        .query_row("SELECT state FROM admission WHERE id=1", [], |r| r.get(0))
        .unwrap();
    let state: Value = serde_json::from_str(&state).unwrap();
    assert!(state["reservation"].is_null(), "{state}");
    assert!(actions(&failed).contains(&"check".to_owned()), "{failed}");
    let record = fs::read_to_string(
        w.sb.pacer_home()
            .join("desktop-updates")
            .join(format!("{id}.json")),
    )
    .unwrap();
    let record: Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["phase"], "error", "{record}");
    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(w.sb.pacer_home().join("desktop-updates")), 0o700);
    assert_eq!(
        mode(
            w.sb.pacer_home()
                .join("desktop-updates")
                .join(format!("{id}.json"))
        ),
        0o600
    );
    // No authorisation was ever granted.
    let native = w.sb.pacer_home().join("desktop-updates/native").join(&id);
    let granted = walk(&native)
        .into_iter()
        .any(|p| p.file_name().is_some_and(|n| n == "service-grant.json"));
    assert!(!granted, "a service grant was written");
    assert!(!w.sb.marker_present(), "the TypeScript core was started");
    w.no_service_tool_calls();
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        }
        out.push(path);
    }
    out
}

/// The actual HTTP/native-channel path, with a CLI-owned fixture registration. Admission
/// holds a launch lease so cancellation is deterministic even when the scheduler ticks.
#[test]
fn an_attached_service_accepts_the_three_field_adopt_and_cancel_requests_over_http() {
    let w = start_with_checks(false);
    let app = w.install_fixture();
    let registration =
        w.sb.home()
            .join("Library/LaunchAgents")
            .join(format!("dev.pacer.acceptance.{}.plist", std::process::id()));
    let old = fs::read_to_string(&registration).unwrap().replace(
        &app.join("Contents/Resources/pacer").display().to_string(),
        &w.sb
            .pacer_bin()
            .canonicalize()
            .unwrap()
            .display()
            .to_string(),
    );
    fs::write(&registration, &old).unwrap();
    let owner = w.sb.pacer_home().join("owner.json");
    fs::write(
        &owner,
        br#"{"schema":1,"owner":"cli","executable":"/fixture/pacer","at":1}"#,
    )
    .unwrap();
    let old_owner = fs::read(&owner).unwrap();
    let lease = pacer_admission::begin_work(
        &w.sb.pacer_home(),
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Launch,
            id: "in-flight-launch".into(),
            label: "fixture launch".into(),
        },
    )
    .unwrap();
    let (_desktop, id) = w.desktop(&app);
    let status = w.wait_for(&id, "adoption offered", |s| {
        actions(s).contains(&"adopt".into())
    });
    assert_eq!(status["ownership"], "attached");
    let (code, body) = w.op("desktop.update.adopt", request(&status, &id, "adopt-http"));
    assert_eq!(code, 200, "{body}");
    let waiting = w.wait_for(&id, "adoption waiting for launch", |s| {
        s["adoption"]["phase"] == "waiting"
            && s["adoption"]["blockers"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
    });
    let cancel = json!({"installationId":id,"requestId":"cancel-http","expectRevision":waiting["adoption"]["revision"]});
    let (code, body) = w.op("desktop.update.adoptCancel", cancel.clone());
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["result"]["adoption"]["phase"], "cancelled", "{body}");
    let (code, body) = w.op("desktop.update.adoptCancel", cancel);
    assert_eq!(code, 200, "{body}");
    lease.finish_unlaunched().unwrap();
    assert_eq!(fs::read_to_string(&registration).unwrap(), old);
    assert_eq!(fs::read(&owner).unwrap(), old_owner);
    let native = w.sb.pacer_home().join("desktop-updates/native").join(id);
    assert!(walk(&native).is_empty(), "helper ran before reservation");
    assert!(!w.sb.marker_present(), "the TypeScript core started");
    w.no_service_tool_calls();
}
