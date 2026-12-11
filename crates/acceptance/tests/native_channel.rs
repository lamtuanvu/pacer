#![cfg(all(feature = "test-seams", target_os = "macos"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S4.12 scenarios: the core-off service answers the desktop helper's native control socket.
//! The socket is bound under a private temporary root (`PACER_TEST_SEAM_NATIVE_ROOT`), never the
//! shared `/private/tmp/pacer-native-<uid>`, and an executable pin stands in for the code
//! signature (`PACER_TEST_SEAM_NATIVE_PEER`). This test process plays the helper. `HOME` and
//! `PACER_HOME` are temporary, `PACER_LOGIN_ENV=off`; no app, helper or service job is touched.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_desktop_native::control::socket_path;
use pacer_desktop_native::frame;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

struct Channel {
    sb: Sandbox,
    root: tempfile::TempDir,
    service: Service,
    path: PathBuf,
}

/// A core-off service with the channel seam; `peer` is the executable pinned for every role.
fn start(peer: &Path) -> Channel {
    // The harness already sets a temporary HOME and PACER_HOME and PACER_LOGIN_ENV=off.
    let mut sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    // A short private root: a unix socket path must stay under 104 bytes.
    let root = tempfile::Builder::new()
        .prefix("pnc")
        .tempdir_in("/tmp")
        .unwrap();
    // The listener refuses a root anyone else can enter; tempfile leaves it at the umask.
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root_path = root.path().canonicalize().unwrap();
    sb.set_env(
        "PACER_TEST_SEAM_NATIVE_ROOT",
        &root_path.display().to_string(),
    );
    sb.set_env("PACER_TEST_SEAM_NATIVE_PEER", &peer.display().to_string());
    let service = sb.serve();
    let uid = nix::unistd::getuid().as_raw();
    let path = socket_path(&root_path, &sb.pacer_home(), service.port, uid).unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(10), || path.exists()),
        "the service bound no native socket at {}: {}",
        path.display(),
        serve_log(&sb)
    );
    Channel {
        sb,
        root,
        service,
        path,
    }
}

fn own_exe() -> PathBuf {
    std::env::current_exe().unwrap().canonicalize().unwrap()
}

fn connect(path: &Path) -> (UnixStream, Value) {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let challenge = frame::read_value(&mut stream).unwrap().unwrap();
    (stream, challenge)
}

fn hello(challenge: &Value, role: &str) -> Value {
    json!({"schema":1,"kind":"hello","nonce":"b".repeat(64),"challenge":challenge["nonce"],"version":"1.0.0","role":role})
}

fn closed(stream: &mut UnixStream) -> bool {
    matches!(frame::read_value(stream), Ok(None) | Err(_))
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

fn refusals(sb: &Sandbox, reason: &str) -> usize {
    let line = format!("pacer: native hello rejected: {reason}");
    serve_log(sb).lines().filter(|l| *l == line).count()
}

#[test]
fn a_helper_registers_on_a_private_socket_and_unknown_requests_fail_closed() {
    let ch = start(&own_exe());
    let socket = fs::symlink_metadata(&ch.path).unwrap();
    assert_eq!(socket.mode() & 0o777, 0o600, "socket mode");
    assert_eq!(socket.uid(), nix::unistd::getuid().as_raw());
    let owner = fs::symlink_metadata(ch.path.with_extension("sock.owner")).unwrap();
    assert_eq!(
        (owner.mode() & 0o777, owner.nlink()),
        (0o600, 1),
        "owner record"
    );
    let (mut stream, challenge) = connect(&ch.path);
    assert_eq!(challenge["kind"], "challenge");
    assert_eq!(challenge["service"]["pid"], ch.service.pid);
    assert_eq!(challenge["port"], ch.service.port);
    assert!(challenge["nonce"].as_str().is_some_and(|n| n.len() == 64));
    frame::write_value(&mut stream, &hello(&challenge, "helper")).unwrap();
    let registered = frame::read_value(&mut stream).unwrap().unwrap();
    assert_eq!(registered["kind"], "registered");
    assert_eq!(registered["nonce"], "b".repeat(64));
    assert!(registered["sessionId"].is_string() && registered["clientId"].is_string());
    let session = registered["sessionId"].clone();
    frame::write_value(
        &mut stream,
        &json!({"schema":1,"kind":"heartbeat","sessionId":session,"sequence":1}),
    )
    .unwrap();
    assert_eq!(
        frame::read_value(&mut stream).unwrap().unwrap(),
        json!({"schema":1,"kind":"alive","sequence":1})
    );
    // A helper context for an installation the update authority does not know closes the
    // session.
    let binding = json!({"schema":1,"commandId":"c-1","installationId":"inst","transactionId":null,"revision":1,"nonce":"a".repeat(64)});
    frame::write_value(&mut stream, &json!({"schema":1,"kind":"helper-context","sessionId":session,"sequence":2,"binding":binding})).unwrap();
    assert!(closed(&mut stream));
    // An oversized frame is refused without reading its body.
    let (mut big, _) = connect(&ch.path);
    use std::io::Write;
    big.write_all(&(1_u32 << 20).to_be_bytes()).unwrap();
    assert!(closed(&mut big));
    assert!(!ch.sb.marker_present(), "the TypeScript core was started");
}

#[test]
fn a_peer_outside_the_pinned_requirement_is_refused_and_logged_once() {
    let ch = start(Path::new("/usr/bin/true"));
    for _ in 0..3 {
        let (mut stream, challenge) = connect(&ch.path);
        frame::write_value(&mut stream, &hello(&challenge, "helper")).unwrap();
        assert!(closed(&mut stream));
    }
    let (mut stream, _) = connect(&ch.path);
    frame::write_value(
        &mut stream,
        &hello(&json!({"nonce":"f".repeat(64)}), "helper"),
    )
    .unwrap();
    assert!(closed(&mut stream));
    assert!(ch.sb.wait_until(Duration::from_secs(5), || refusals(
        &ch.sb,
        "challenge mismatch"
    ) == 1));
    assert_eq!(
        refusals(&ch.sb, "verifyPeer: code requirement"),
        1,
        "{}",
        serve_log(&ch.sb)
    );
}

#[test]
fn a_desktop_outside_an_app_bundle_is_refused_by_the_update_authority() {
    // S4.11: the authority admits only `<bundle>.app/Contents/MacOS/pacer`; this test binary
    // passes the executable pin but is no desktop bundle.
    let ch = start(&own_exe());
    for _ in 0..2 {
        let (mut stream, challenge) = connect(&ch.path);
        frame::write_value(&mut stream, &hello(&challenge, "desktop")).unwrap();
        assert!(closed(&mut stream));
    }
    assert!(
        ch.sb
            .wait_until(Duration::from_secs(5), || refusals(&ch.sb, "verifyPeer")
                == 1)
    );
}

#[test]
fn stopping_the_service_removes_its_socket_and_owner_record() {
    let ch = start(&own_exe());
    let Channel {
        sb,
        root,
        mut service,
        path,
    } = ch;
    // The SIGTERM handler is in place once the service answers HTTP.
    assert_eq!(sb.http_raw(&service, "GET", "/health").status, 200);
    let status = service.terminate(Duration::from_secs(15));
    assert_eq!(status.and_then(|s| s.code()), Some(0), "{}", serve_log(&sb));
    assert!(!path.exists(), "{}", serve_log(&sb));
    assert!(!path.with_extension("sock.owner").exists());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn a_build_without_the_fixture_feature_has_no_native_transport_self_test() {
    let sb = Sandbox::new(Opts::core_off());
    let out = sb.cli(&["--pacer-native-transport-test"]);
    assert_ne!(out.code, 0, "{out:?}");
    assert!(!sb.marker_present(), "the TypeScript core was started");
}
