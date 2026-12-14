//! The real spawn path against a fake helper process (`examples/helper_stub.rs`), copied into a
//! temporary app bundle. No real app, helper or install is touched.
use pacer_desktop_native::adapter::{
    AdapterCommand, Arch, Binding, Candidate, Command, FrameKind, Installation, Outcome, Ownership,
};
use pacer_desktop_native::peer::{CodeIdentity, ProcessDetails, Role};
use pacer_desktop_native::pipe::{self, Failure, Handoff, HelperIdentity, Options, Prepared};
use pacer_desktop_native::spawn::{self, BUNDLED_HELPER, Service, SpawnError};
use pacer_desktop_native::{ProcessIdentity, RELEASE_IDENTIFIERS as IDS};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Stands in for the pinned code requirement: the helper image must hash to the stub's hash.
struct HashPins(String);
fn digest(path: &Path) -> String {
    std::fs::read(path)
        .map(|b| format!("{:x}", Sha256::digest(b)))
        .unwrap_or_default()
}
impl CodeIdentity for HashPins {
    fn check_static(&self, path: &Path, role: Role) -> bool {
        role == Role::Helper && digest(path) == self.0
    }
    fn check_process(
        &self,
        process: &ProcessDetails,
        _token: Option<&[u32; 8]>,
        role: Role,
    ) -> bool {
        role == Role::Helper && digest(&process.executable) == self.0
    }
}

fn stub() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let debug = exe
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    debug.join("examples").join("helper_stub")
}

struct Home {
    temp: tempfile::TempDir,
}
impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
        for dir in ["home", "user", "app/pacer.app/Contents/Resources"] {
            let ok = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(temp.path().join(dir));
            assert!(ok.is_ok());
        }
        let helper = temp.path().join("app/pacer.app").join(BUNDLED_HELPER);
        assert!(
            std::fs::copy(stub(), &helper).is_ok(),
            "build the helper_stub example first"
        );
        Self { temp }
    }
    fn pacer_home(&self) -> PathBuf {
        self.temp
            .path()
            .join("home")
            .canonicalize()
            .unwrap_or_default()
    }
    fn app(&self) -> PathBuf {
        self.temp.path().join("app/pacer.app")
    }
    fn pins(&self) -> HashPins {
        HashPins(digest(&self.app().join(BUNDLED_HELPER)))
    }
    fn mode(&self, mode: &str) {
        assert!(std::fs::write(self.pacer_home().join("stub-mode"), mode).is_ok());
    }
    fn observed(&self) -> Value {
        let text = std::fs::read_to_string(self.pacer_home().join("stub-observed.json"))
            .unwrap_or_default();
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }
    fn commands(&self) -> usize {
        std::fs::read_dir(
            self.pacer_home()
                .join("desktop-updates/native/inst/commands"),
        )
        .map(Iterator::count)
        .unwrap_or(0)
    }
}

fn install(home: &Path) -> AdapterCommand {
    let target = Installation {
        id: "inst".into(),
        app_path: "/Applications/pacer.app".into(),
        bundle_id: IDS.app.into(),
        owner_uid: 501,
        arch: Arch::Aarch64,
        pacer_home: home.display().to_string(),
        port: 7433,
        service_label: "com.pacer.serve".into(),
        ownership: Ownership::Managed,
        version: "1.0.0".into(),
    };
    let candidate = Candidate {
        version: "1.1.0".into(),
        arch: Arch::Aarch64,
        sha256: "a".repeat(64),
        signature: "sig".into(),
        url: "https://example.invalid/1.1.0.tar.gz".into(),
        protocol_majors: vec![3],
        rollback_compatible: true,
        notes: String::new(),
    };
    let binding = Binding::fresh("inst", Some("tx-1"), 1).unwrap_or_else(|_| unreachable!());
    AdapterCommand {
        binding,
        command: Command::Install { candidate, target },
    }
}

fn service(home: &Home) -> Service {
    Service {
        pacer_home: home.pacer_home(),
        user_home: home.temp.path().join("user"),
        port: 7433,
        identity: ProcessIdentity::own().unwrap_or_else(|| unreachable!()),
        executable: std::env::current_exe().unwrap_or_default(),
    }
}

fn identity() -> HelperIdentity {
    HelperIdentity {
        version: "1.0.0".into(),
        bundle_id: IDS.app.into(),
        arch: Arch::Aarch64,
    }
}

fn run(
    home: &Home,
) -> (
    Result<pipe::Prepared, ()>,
    Result<FrameKind, pipe::AdapterError>,
    Option<u32>,
) {
    let pins = home.pins();
    let staged = spawn::stage(&home.pacer_home(), "inst", &home.app(), &pins);
    let Ok(staged) = staged else {
        unreachable!("staging failed: {staged:?}")
    };
    let mode = std::fs::metadata(&staged.helper)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0);
    assert_eq!(mode, 0o700);
    let helper = staged.helper.clone();
    let spawned = spawn::spawn(&helper, Some(staged), &service(home), identity(), &pins);
    let Ok((pipe, child)) = spawned else {
        unreachable!("spawn failed")
    };
    let command = install(&home.pacer_home());
    let mut seen = Err(());
    let mut grant = |prepared: &Prepared| {
        seen = Ok(prepared.clone());
        true
    };
    let mut options = Options::for_command(&command.command);
    options.timeout = std::time::Duration::from_secs(20);
    options.authorize = Some(&mut grant);
    let result = pipe::run(pipe, &command, &IDS, options).map(|f| f.kind);
    (seen, result, Some(child.pid))
}

#[test]
fn a_spawned_helper_sees_the_service_as_its_parent_and_commits() {
    let home = Home::new();
    home.mode("commit");
    let (prepared, result, _) = run(&home);
    assert_eq!(
        result.as_ref().ok(),
        Some(&FrameKind::Outcome(Outcome::Committed)),
        "{result:?}"
    );
    assert!(prepared.is_ok_and(|p| p.reservation_id == "tx-1"));
    let observed = home.observed();
    assert_eq!(observed["ppid"], std::process::id());
    assert_eq!(observed["ppid"], observed["bootstrap"]["service"]["pid"]);
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_default();
    assert_eq!(
        observed["bootstrap"]["executable"],
        exe.display().to_string()
    );
    assert_eq!(
        observed["bootstrap"]["home"],
        home.pacer_home().display().to_string()
    );
    assert_eq!(observed["bootstrap"]["kind"], "helper-bootstrap");
    assert_eq!(observed["argv"], serde_json::json!(["--ota-pipe"]));
    let mut env: Vec<String> = serde_json::from_value(observed["env"].clone()).unwrap_or_default();
    env.sort();
    env.retain(|k| k != "__CF_USER_TEXT_ENCODING");
    assert_eq!(env, ["HOME", "PACER_HOME", "PATH"]);
    // The staged copy is removed once the helper exited.
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(home.commands(), 0);
}

#[test]
fn a_failed_update_reports_restored() {
    let home = Home::new();
    home.mode("restore");
    let (_, result, _) = run(&home);
    assert_eq!(result.ok(), Some(FrameKind::Outcome(Outcome::Restored)));
}

#[test]
fn a_helper_closing_mid_handshake_leaves_no_reservation_held() {
    let home = Home::new();
    home.mode("close-before-prepared");
    let reserved = pacer_admission::reserve(&home.pacer_home(), "tx-1", &[]).map(|r| r.reserved);
    assert_eq!(reserved.ok(), Some(true));
    let (prepared, result, pid) = run(&home);
    assert!(prepared.is_err());
    let error = result.err().unwrap_or_else(|| unreachable!());
    assert_eq!(
        (error.reason, error.handoff),
        (Failure::Closed, Handoff::None)
    );
    let released = pipe::release_before_handoff(&home.pacer_home(), "tx-1", false, &error);
    assert_eq!(released.ok(), Some(true));
    assert_eq!(
        pacer_admission::has_reservation(&home.pacer_home(), "tx-1").ok(),
        Some(false)
    );
    assert!(
        pid.is_some_and(|pid| ProcessIdentity::of(pid).is_none()),
        "the helper was reaped"
    );
}

#[test]
fn a_helper_failing_its_code_requirement_is_never_started_or_left_staged() {
    let home = Home::new();
    let wrong = HashPins("0".repeat(64));
    let staged = spawn::stage(&home.pacer_home(), "inst", &home.app(), &wrong);
    assert_eq!(staged.err(), Some(SpawnError::Integrity));
    assert_eq!(home.commands(), 0);
    let link = home.pacer_home().join("desktop-updates/native/evil");
    assert!(
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home.temp.path().join("elsewhere"))
            .is_ok()
    );
    assert!(std::os::unix::fs::symlink(home.temp.path().join("elsewhere"), &link).is_ok());
    let through_link = spawn::stage(&home.pacer_home(), "evil", &home.app(), &home.pins());
    assert_eq!(through_link.err(), Some(SpawnError::DataFolder));
    assert_eq!(
        std::fs::read_dir(home.temp.path().join("elsewhere"))
            .map(Iterator::count)
            .ok(),
        Some(0)
    );
    assert!(spawn::stage(&home.pacer_home(), "../x", &home.app(), &home.pins()).is_err());
}

fn spawn_hanging(home: &Home) -> (pipe::HelperPipe, u32) {
    home.mode("hang");
    let pins = home.pins();
    let Ok(staged) = spawn::stage(&home.pacer_home(), "inst", &home.app(), &pins) else {
        unreachable!("staging failed")
    };
    let helper = staged.helper.clone();
    let spawned = spawn::spawn(&helper, Some(staged), &service(home), identity(), &pins);
    let Ok((pipe, child)) = spawned else {
        unreachable!("spawn failed")
    };
    (pipe, child.pid)
}

fn gone_within(pid: u32, within: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + within;
    while std::time::Instant::now() < end {
        if ProcessIdentity::of(pid).is_none() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn an_install_without_an_authoriser_stops_the_spawned_helper() {
    let home = Home::new();
    let (pipe, pid) = spawn_hanging(&home);
    let command = install(&home.pacer_home());
    let result = pipe::run(pipe, &command, &IDS, Options::for_command(&command.command));
    assert_eq!(result.err().map(|e| e.reason), Some(Failure::Unavailable));
    assert!(
        gone_within(pid, std::time::Duration::from_secs(1)),
        "the helper still runs"
    );
    assert_eq!(home.commands(), 0);
}

#[test]
fn a_dropped_helper_that_was_never_handed_off_is_killed_after_a_grace() {
    let home = Home::new();
    let (pipe, pid) = spawn_hanging(&home);
    let started = std::time::Instant::now();
    drop(pipe);
    assert!(
        gone_within(pid, std::time::Duration::from_secs(6)),
        "the helper outlived its guard"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(1500));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(home.commands(), 0);
}
