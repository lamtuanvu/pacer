#![allow(clippy::unwrap_used, clippy::expect_used)]
use pacer_desktop_native::{
    IDENTIFIERS, ProcessIdentity,
    adapter::*,
    channel::{self, Authority as _, Reply},
    control, frame, journal,
    peer::{CodeIdentity, ProcessDetails, Role, VerifiedPeer},
    pipe::{self, HelperPipe, HelperProcess},
    spawn::Service,
};
use pacer_desktop_update::{
    Request,
    adopt::{self, native, store},
    authority::{Authority, Config},
    deps::*,
    helper::NativeAdapter,
    installation::{self, Context},
};
use pacer_foundation::api::CoreError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};
fn private(path: &Path, bytes: &[u8]) {
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes).unwrap();
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(temp, path).unwrap();
}
fn write(path: &Path, v: &Value) {
    private(path, v.to_string().as_bytes());
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn identity(pid: u32, boot: &str) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        birth: format!("birth-{pid}"),
        boot_id: boot.into(),
    }
}
struct Code;
impl CodeIdentity for Code {
    fn check_static(&self, _: &Path, _: Role) -> bool {
        true
    }
    fn check_process(&self, _: &ProcessDetails, _: Option<&[u32; 8]>, _: Role) -> bool {
        true
    }
}
type Effects = Arc<Mutex<Vec<(u64, String, Option<Value>)>>>;
pub struct State {
    pub context: Context,
    app: PathBuf,
    old: PathBuf,
    new: PathBuf,
    pub owner: PathBuf,
    original: String,
    managed: String,
    current: Mutex<Option<Arc<Authority>>>,
    desktop: Mutex<ProcessIdentity>,
    service: Mutex<ProcessIdentity>,
    pub helper_process: Mutex<ProcessIdentity>,
    executable: Mutex<PathBuf>,
    connection: Mutex<u64>,
    peers: Arc<Mutex<Vec<ProcessDetails>>>,
    pub effects: Effects,
    pub calls: Mutex<Vec<String>>,
    pub protocol: Mutex<Vec<String>>,
    pub fail_new: AtomicBool,
    pub crash: AtomicBool,
    pub bad_proof: AtomicBool,
    pub bad_digest: AtomicBool,
    channel: channel::ChannelHandle,
}
impl State {
    fn roots(&self) -> pacer_install::roots::InstallRoots {
        pacer_install::roots::InstallRoots::resolve(&std::collections::HashMap::from([
            ("HOME".into(), self.context.home.display().to_string()),
            (
                "PACER_HOME".into(),
                self.context.pacer_home.display().to_string(),
            ),
            ("PACER_APP_PATH".into(), self.app.display().to_string()),
            (
                "PACER_INSTALL_DIR".into(),
                self.old.parent().unwrap().display().to_string(),
            ),
        ]))
        .unwrap()
    }
    pub fn set_desktop_owner(&self) -> pacer_install::owner::OwnerRecord {
        write(
            &self.owner,
            &json!({"schema":1,"owner":"desktop","executable":self.new,"at":1}),
        );
        pacer_install::owner::read_owner(&self.roots()).unwrap()
    }
    pub fn cli_owner_refused(&self) -> bool {
        pacer_install::owner::owner_refusal(
            &self.roots(),
            "service install",
            &std::collections::HashMap::new(),
            &self.old,
        )
        .is_some()
    }
    pub fn bundled_owner_refused(&self) -> bool {
        pacer_install::owner::owner_refusal(
            &self.roots(),
            "service install",
            &std::collections::HashMap::new(),
            &self.new,
        )
        .is_some()
    }
    pub fn authority(&self) -> Arc<Authority> {
        self.current.lock().unwrap().as_ref().unwrap().clone()
    }
    pub fn registration(&self) -> PathBuf {
        self.context.registration_path(&self.context.home)
    }
    fn reset_authority(&self, service: ProcessIdentity, executable: PathBuf) {
        *self.service.lock().unwrap() = service.clone();
        *self.executable.lock().unwrap() = executable.clone();
        let peers = self.peers.clone();
        let effects = self.effects.clone();
        let a = Authority::with_process_reader(
            Config {
                context: self.context.clone(),
                service,
                executable,
                version: "1.0.0".into(),
                code: Arc::new(Code),
                verify_service: Arc::new(|_| true),
                service_launch: None,
            },
            Arc::new(move |pid| {
                peers
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|p| p.identity.pid == pid)
                    .cloned()
            }),
            Arc::new(move |id, kind, _, plan| {
                effects
                    .lock()
                    .unwrap()
                    .push((id, kind.into(), plan.cloned()));
                Ok(())
            }),
        );
        *self.current.lock().unwrap() = Some(a);
    }
    fn connect(&self, plan: Option<Value>) -> channel::Session {
        let a = self.authority();
        let process = self.desktop.lock().unwrap().clone();
        self.peers.lock().unwrap().push(ProcessDetails {
            identity: process.clone(),
            uid: nix::unistd::getuid().as_raw(),
            parent_pid: 1,
            executable: self.app.join("Contents/MacOS/pacer"),
        });
        let peer = VerifiedPeer {
            process: process.clone(),
            executable: self.app.join("Contents/MacOS/pacer"),
            role: Role::Desktop,
        };
        let hello = control::Hello {
            role: Role::Desktop,
            version: "1.0.0".into(),
            nonce: "n".into(),
            challenge: "c".into(),
            ticket: None,
            adoption: plan.clone(),
        };
        let admitted = a.admit_desktop(&peer, &hello).unwrap();
        let mut conn = self.connection.lock().unwrap();
        *conn += 1;
        let s = channel::Session {
            connection: *conn,
            role: Role::Desktop,
            process: process.clone(),
            executable: peer.executable,
            session_id: admitted.session_id.unwrap(),
            client_id: format!("client-{}", *conn),
            installation: admitted.installation.clone(),
        };
        drop(conn);
        a.registered(&s);
        let proof=plan.as_ref().map(|p| { let managed=self.executable.lock().unwrap().as_path()==self.new; let selected=&p[if managed{"managed"}else{"original"}]; json!({"installationId":p["installationId"],"transactionId":p["transactionId"],"resultingInstallationId":selected["installationId"],"branch":selected["branch"],"desktop":process,"nativeSessionId":s.session_id,"desktopVersion":"1.0.0","service":*self.service.lock().unwrap(),"serviceVersion":"1.0.0","protocol":3,"desktopSignedIn":true,"validStateRead":true})});
        let mut body = json!({"schema":1,"kind":"desktop-ready","sessionId":s.session_id,"sequence":1,"validStateRead":true,"protocol":3,"serviceVersion":"1.0.0","proof":null,"adoptionProof":proof});
        if self.bad_proof.load(Ordering::SeqCst) && plan.is_some() {
            body["adoptionProof"]["service"]["birth"] = json!("forged");
        }
        if plan.is_none() {
            body.as_object_mut().unwrap().remove("adoptionProof");
        }
        let request = control::parse_request(&body).unwrap();
        let reply = a.handle(&s, &request, self.channel.channel());
        if self.bad_proof.load(Ordering::SeqCst) && plan.is_some() {
            assert!(reply.is_err());
        } else {
            assert!(reply.is_ok());
        }
        s
    }
    fn request(&self, b: &Binding, kind: &str, extra: Value) -> Value {
        self.protocol.lock().unwrap().push(kind.into());
        let a = self.authority();
        let helper_process = self.helper_process.lock().unwrap().clone();
        let s = channel::Session {
            connection: 9000,
            role: Role::Helper,
            process: helper_process.clone(),
            executable: self.app.join(installation::BUNDLED_HELPER_PATH),
            session_id: format!("helper-{}", helper_process.pid),
            client_id: format!("helper-client-{}", helper_process.pid),
            installation: None,
        };
        a.registered(&s);
        let mut body = json!({"schema":1,"kind":kind,"sessionId":s.session_id,"sequence":1,"transactionKind":"adoption","binding":b});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let request = control::parse_request(&body).unwrap();
        let result = a.handle(&s, &request, self.channel.channel()).unwrap();
        a.closed(s.connection);
        match result {
            Reply::Frame(v) | Reply::FrameThenShutdown(v) => v,
        }
    }
    pub fn switch(&self, managed: bool) {
        self.calls.lock().unwrap().push(format!(
            "switch:{}",
            if managed { "managed" } else { "original" }
        ));
        private(
            &self.registration(),
            if managed {
                self.managed.as_bytes()
            } else {
                self.original.as_bytes()
            },
        );
    }
    fn launch(&self, _b: &Binding, managed: bool, boot: &str, recovering: bool) {
        self.calls.lock().unwrap().push(format!(
            "launch:{}",
            if managed { "managed" } else { "original" }
        ));
        self.reset_authority(
            identity(if managed { 30 } else { 31 }, boot),
            if managed {
                self.new.clone()
            } else {
                self.old.clone()
            },
        );
        if recovering {
            self.connect(None);
        } else {
            self.connect(Some(self.delivered_plan()));
        }
    }
    fn delivered_plan(&self) -> Value {
        self.effects
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|(_, kind, plan)| {
                (kind == "adoption-reconnect")
                    .then(|| plan.clone())
                    .flatten()
            })
            .unwrap()
    }
}
struct Router(Arc<State>);
impl Native for Router {
    fn sessions(&self) -> Vec<Session> {
        self.0.authority().sessions()
    }
    fn reverify(&self, s: &Session) -> Result<(), CoreError> {
        self.0.authority().reverify(s)
    }
    fn adoptions(&self) -> bool {
        true
    }
    fn inspect_adoption(&self, s: &Session) -> Result<store::Authority, CoreError> {
        self.0.authority().inspect_adoption(s)
    }
    fn authorize_adoption(
        &self,
        s: &Session,
        r: &store::Record,
        p: &pipe::Prepared,
    ) -> Result<bool, CoreError> {
        self.0.authority().authorize_adoption(s, r, p)
    }
    fn verify_adoption_outcome(
        &self,
        r: &store::Record,
        o: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        self.0.authority().verify_adoption_outcome(r, o)
    }
}
struct Clock(String);
impl pacer_desktop_update::deps::Clock for Clock {
    fn now_s(&self) -> f64 {
        1800000000.0
    }
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
    fn boot_id(&self) -> String {
        self.0.clone()
    }
}
pub struct Helper {
    state: Arc<State>,
    pub generation: u32,
}
struct Process {
    exit: Arc<AtomicI32>,
    thread: Option<JoinHandle<()>>,
}
impl HelperProcess for Process {
    fn try_exit(&mut self) -> std::io::Result<Option<i32>> {
        let n = self.exit.load(Ordering::SeqCst);
        Ok((n != i32::MIN).then_some(n))
    }
    fn abort(&mut self) {}
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}
impl Adapter for Helper {
    fn capable(&self, n: &str) -> bool {
        matches!(n, "adopt" | "recover-adoption")
    }
    fn run(&self, r: &AdapterRequest, h: Hooks<'_>) -> Result<AdapterFrame, Failure> {
        let state = self.state.clone();
        let a = state.authority();
        let service = state.service.lock().unwrap().clone();
        let adapter = NativeAdapter {
            context: state.context.clone(),
            service: Service {
                pacer_home: state.context.pacer_home.clone(),
                user_home: state.context.home.clone(),
                port: 43179,
                identity: service,
                executable: state.executable.lock().unwrap().clone(),
            },
            code: Arc::new(Code),
            native: a,
            log: Box::new(|s| eprintln!("{s}")),
        };
        adapter.run_with_pipe(r, h, &|command, target| {
            let (input, mut helper_in) = UnixStream::pair().unwrap();
            let (mut helper_out, output) = UnixStream::pair().unwrap();
            helper_in
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let c = command.clone();
            let state = state.clone();
            let exit = Arc::new(AtomicI32::new(i32::MIN));
            let done = exit.clone();
            let thread = std::thread::spawn(move || {
                drive(&state, &c, &mut helper_in, &mut helper_out);
                done.store(0, Ordering::SeqCst);
            });
            Ok(HelperPipe {
                identity: pipe::HelperIdentity {
                    version: target.version.clone(),
                    bundle_id: target.bundle_id.clone(),
                    arch: target.arch,
                },
                input: Box::new(input),
                output: Box::new(output),
                process: Box::new(Process {
                    exit,
                    thread: Some(thread),
                }),
            })
        })
    }
}
fn send(out: &mut UnixStream, b: &Binding, seq: u64, kind: Value) {
    let mut v = json!(b);
    v["sequence"] = json!(seq);
    v.as_object_mut()
        .unwrap()
        .extend(kind.as_object().unwrap().clone());
    frame::write_value(out, &v).unwrap();
}
fn persist(tx: &native::Transaction, j: &Value) {
    write(&tx.dir.join("adoption-journal.json"), j);
}
fn prepare(state: &State, b: &Binding) -> native::Transaction {
    let ctx = state.request(b, "adoption-context", json!({}));
    let r = store::read(&state.context.pacer_home, &b.installation_id)
        .unwrap()
        .unwrap();
    assert_eq!(ctx["source"], json!(r.authority));
    let dir = state
        .context
        .pacer_home
        .join("desktop-updates/native")
        .join(&b.installation_id)
        .join(b.transaction_id.as_ref().unwrap());
    fs::create_dir_all(&dir).unwrap();
    for p in [
        &dir,
        dir.parent().unwrap(),
        dir.parent().unwrap().parent().unwrap(),
    ] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let asset = |name: &str, bytes: &[u8]| json!({"relativePath":name,"sha256":format!("{:x}",Sha256::digest(bytes))});
    private(&dir.join("old-registration"), state.original.as_bytes());
    private(&dir.join("new-registration"), state.managed.as_bytes());
    private(&dir.join("pacer-update-helper"), b"fake-helper");
    let mut expected = r.authority.target.clone();
    expected.ownership = Ownership::Managed;
    expected.id = installation::fingerprint(&expected, state.new.to_str().unwrap(), &state.managed);
    let m = json!({"schema":1,"transactionKind":"adoption","binding":b,"source":r.authority,"request":ctx["request"],"expectedNewInstallationId":expected.id,"managedLaunchId":"a".repeat(64),"originalLaunchId":"b".repeat(64),"oldRegistration":asset("old-registration",state.original.as_bytes()),"newRegistration":asset("new-registration",state.managed.as_bytes()),"recoveryJob":{"label":"dev.pacer.test.recovery","helper":asset("pacer-update-helper",b"fake-helper")}});
    write(&dir.join("adoption-prepared.json"), &m);
    let digest = journal::read_record(&dir, "adoption-prepared.json")
        .unwrap()
        .1;
    write(
        &dir.join("adoption-journal.json"),
        &json!({"schema":1,"transactionKind":"adoption","revision":0,"manifestSha256":digest,"state":"prepared","authorization":null,"steps":[],"verificationStarted":null,"restorationStarted":null,"restorationHistory":[],"verificationProof":null,"restorationProof":null,"unchangedRegistration":null,"error":null}),
    );
    native::read(
        &state.context.pacer_home,
        &b.installation_id,
        b.transaction_id.as_ref().unwrap(),
        false,
    )
    .unwrap()
}
fn step(j: &mut Value, boot: &str, action: Value, evidence: Value) {
    j["revision"] = json!(j["revision"].as_u64().unwrap() + 1);
    let rev = j["revision"].clone();
    j["steps"].as_array_mut().unwrap().push(
        json!({"action":action,"intentRevision":rev,"intentBootId":boot,"evidence":evidence}),
    );
}
fn drive(state: &State, c: &AdapterCommand, input: &mut UnixStream, out: &mut UnixStream) {
    let received = frame::read_value(input).unwrap().unwrap();
    assert_eq!(received["command"], c.command.name());
    let b = &c.binding;
    let recovering = matches!(c.command, Command::RecoverAdoption);
    send(
        out,
        b,
        0,
        json!({"kind":"hello","version":"1.0.0","bundleId":IDENTIFIERS.app,"arch":if cfg!(target_arch="aarch64"){"aarch64"}else{"x86_64"}}),
    );
    let tx = if recovering {
        native::read(
            &state.context.pacer_home,
            &b.installation_id,
            b.transaction_id.as_ref().unwrap(),
            false,
        )
        .unwrap()
    } else {
        prepare(state, b)
    };
    let mut j = tx.journal.clone();
    let boot = state.service.lock().unwrap().boot_id.clone();
    if !recovering {
        send(
            out,
            b,
            1,
            json!({"kind":"prepared","reservationId":tx.record.transaction_id,"journalSha256":if state.bad_digest.load(Ordering::SeqCst) {"f".repeat(64)} else {tx.digest.clone()}}),
        );
        let Some(authorization) = frame::read_value(input).unwrap() else {
            assert!(state.bad_digest.load(Ordering::SeqCst));
            assert!(!tx.dir.join("service-adoption-grant.json").exists());
            return;
        };
        assert_eq!(authorization["kind"], "authorize-install");
        let grant = read(&tx.dir.join("service-adoption-grant.json"));
        assert_eq!(authorization, grant["authorization"]);
        j["authorization"] = grant["authorization"].clone();
        j["state"] = json!("switching");
        persist(&tx, &j);
        send(
            out,
            b,
            2,
            json!({"kind":"authorized","reservationId":tx.record.transaction_id,"journalSha256":tx.digest}),
        );
        state.request(b,"adoption-reconnect",json!({"plan":native::reconnect(&native::read(&state.context.pacer_home,&b.installation_id,&tx.record.transaction_id,false).unwrap())}));
        state.request(b, "adoption-suppress", json!({}));
        state.request(
            b,
            "adoption-shutdown",
            json!({"expected":*state.service.lock().unwrap()}),
        );
        state.switch(true);
        if state.crash.swap(false, Ordering::SeqCst) {
            return;
        }
    }
    let managed = !recovering && !state.fail_new.load(Ordering::SeqCst);
    if !managed {
        if !recovering {
            state.calls.lock().unwrap().push("launch:managed".into());
        }
        state.switch(false);
    }
    let launch = if managed {
        "a".repeat(64)
    } else if recovering {
        "c".repeat(64)
    } else {
        "b".repeat(64)
    };
    let branch = if managed { "managed" } else { "original" };
    step(
        &mut j,
        &boot,
        json!({"kind":"launch-service","branch":branch,"launchId":launch}),
        Value::Null,
    );
    persist(&tx, &j);
    state.launch(b, managed, &boot, recovering);
    let evidence = state.request(b, "adoption-observe-launch", json!({"branch":branch}));
    assert!(!evidence.is_null());
    j["steps"].as_array_mut().unwrap().last_mut().unwrap()["evidence"] =
        json!({"kind":"launched","branch":branch,"launch":evidence});
    if recovering {
        let ctx = state.request(b, "adoption-recovery-context", json!({}));
        assert!(!ctx.is_null());
        let capability = json!({"bootId":boot,"desktop":ctx["desktop"],"nativeSessionId":ctx["nativeSessionId"],"originalLaunchId":launch});
        step(
            &mut j,
            &boot,
            json!({"kind":"prepare-recovery-reconnect","capability":capability}),
            json!({"kind":"complete"}),
        );
        j["recoveryReconnects"] = json!([capability]);
        persist(&tx, &j);
        state.request(b,"adoption-reconnect",json!({"plan":native::reconnect(&native::read(&state.context.pacer_home,&b.installation_id,&tx.record.transaction_id,false).unwrap())}));
        // The fake desktop consumes the actual effect transport's plan.
        let id = *state.connection.lock().unwrap();
        state.authority().closed(id);
        state.connect(Some(state.delivered_plan()));
    }
    persist(&tx, &j);
    let proof = state.request(b, "adoption-readiness", json!({"branch":branch}));
    if state.bad_proof.load(Ordering::SeqCst) {
        assert!(proof.is_null());
        return;
    }
    assert!(!proof.is_null());
    j[if managed {
        "verificationProof"
    } else {
        "restorationProof"
    }] = proof;
    j["state"] = json!(if managed { "committed" } else { "restored" });
    persist(&tx, &j);
    if managed {
        write(
            &state.owner,
            &json!({"schema":1,"owner":"desktop","executable":state.new,"at":1800000000}),
        );
    }
    state.request(b, "adoption-release", json!({}));
    send(
        out,
        b,
        if recovering { 1 } else { 3 },
        json!({"kind":"outcome","outcome":if managed{"committed"}else{"restored"}}),
    );
}
pub struct World {
    pub _root: tempfile::TempDir,
    pub state: Arc<State>,
    pub runtime: Arc<adopt::Runtime>,
    pub helper: Arc<Helper>,
    pub id: String,
}
impl World {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let home = base.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let app = base.join("apps/Fixture.app");
        fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        let arch = if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x86_64"
        };
        fs::write(app.join(installation::BUNDLE_RELEASE_PATH),json!({"schema":1,"bundleId":IDENTIFIERS.app,"version":"1.0.0","arch":arch,"protocolMajors":[3],"admissionProtocol":1,"rollbackCompatible":true,"nativeTransportAbi":1}).to_string()).unwrap();
        fs::write(app.join("Contents/Info.plist"),format!("<plist><dict><key>CFBundleIdentifier</key><string>{}</string><key>CFBundleShortVersionString</key><string>1.0.0</string><key>CFBundleExecutable</key><string>pacer</string></dict></plist>",IDENTIFIERS.app)).unwrap();
        let old = base.join("bin/pacer");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        let new = app.join(installation::BUNDLED_CLI_PATH);
        for p in [
            &old,
            &new,
            &app.join("Contents/MacOS/pacer"),
            &app.join(installation::BUNDLED_HELPER_PATH),
        ] {
            fs::write(p, b"fake executable, never launched").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let context = Context {
            home: home.clone(),
            pacer_home: home.clone(),
            port: Some("43179".into()),
            label: "dev.pacer.test.adoption".into(),
        };
        let original = format!(
            "<plist><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string><string>serve</string><string>--port</string><string>43179</string></array><key>EnvironmentVariables</key><dict><key>HOME</key><string>{}</string><key>PACER_HOME</key><string>{}</string><key>PACER_PORT</key><string>43179</string><key>PATH</key><string>/fixture/bin</string></dict><key>RunAtLoad</key><true/></dict></plist>",
            context.label,
            old.display(),
            home.display(),
            home.display()
        );
        let managed = original.replace(old.to_str().unwrap(), new.to_str().unwrap());
        let reg = context.registration_path(&home);
        fs::create_dir_all(reg.parent().unwrap()).unwrap();
        private(&reg, original.as_bytes());
        let owner = home.join("owner.json");
        write(
            &owner,
            &json!({"schema":1,"owner":"cli","executable":old,"at":1}),
        );
        let listener = UnixListener::bind(base.join("channel.sock")).unwrap();
        let channel = channel::Channel::start(
            listener,
            channel::Config::new(43179, identity(11, "boot-1"), "1.0.0"),
            Arc::new(Code),
            Arc::new(channel::Deny),
        )
        .unwrap();
        let state = Arc::new(State {
            context,
            app,
            old: old.clone(),
            new,
            owner,
            original,
            managed,
            current: Mutex::new(None),
            desktop: Mutex::new(identity(10, "boot-1")),
            service: Mutex::new(identity(11, "boot-1")),
            helper_process: Mutex::new(identity(9000, "boot-1")),
            executable: Mutex::new(old.clone()),
            connection: Mutex::new(0),
            peers: Arc::new(Mutex::new(vec![])),
            effects: Arc::new(Mutex::new(vec![])),
            calls: Mutex::new(vec![]),
            protocol: Mutex::new(vec![]),
            fail_new: AtomicBool::new(false),
            crash: AtomicBool::new(false),
            bad_proof: AtomicBool::new(false),
            bad_digest: AtomicBool::new(false),
            channel,
        });
        state.reset_authority(identity(11, "boot-1"), old);
        state.connect(None);
        let id = state.authority().sessions()[0].installation.id.clone();
        let helper = Arc::new(Helper {
            state: state.clone(),
            generation: 1,
        });
        let runtime = adopt::Runtime::new(
            home,
            Arc::new(Router(state.clone())),
            Some(helper.clone()),
            Arc::new(Admission(state.context.pacer_home.clone())),
            Arc::new(Clock("boot-1".into())),
        );
        runtime.start().unwrap();
        Self {
            _root: root,
            state,
            runtime,
            helper,
            id,
        }
    }
    pub fn request(&self, id: &str, revision: u64) -> Request {
        Request {
            installation_id: self.id.clone(),
            request_id: id.into(),
            expect_revision: revision,
        }
    }
    pub fn begin(&self) -> store::Record {
        self.runtime.adopt(&self.request("adopt", 0)).unwrap()
    }
    pub fn tick(&self) {
        self.runtime.tick().unwrap();
        assert!(self.runtime.settled(Duration::from_secs(15)));
    }
    pub fn record(&self) -> store::Record {
        store::read(&self.state.context.pacer_home, &self.id)
            .unwrap()
            .unwrap()
    }
    pub fn reboot(&mut self) {
        self.runtime.stop();
        assert!(self.runtime.settled(Duration::from_secs(10)));
        self.state.peers.lock().unwrap().clear();
        *self.state.helper_process.lock().unwrap() = identity(9001, "boot-2");
        *self.state.desktop.lock().unwrap() = identity(110, "boot-2");
        self.state.reset_authority(
            identity(111, "boot-2"),
            if fs::read_to_string(self.state.registration()).unwrap() == self.state.managed {
                self.state.new.clone()
            } else {
                self.state.old.clone()
            },
        );
        self.state.connect(None);
        self.helper = Arc::new(Helper {
            state: self.state.clone(),
            generation: 2,
        });
        self.runtime = adopt::Runtime::new(
            self.state.context.pacer_home.clone(),
            Arc::new(Router(self.state.clone())),
            Some(self.helper.clone()),
            Arc::new(Admission(self.state.context.pacer_home.clone())),
            Arc::new(Clock("boot-2".into())),
        );
        self.runtime.start().unwrap();
    }
    pub fn assert_terminal(&self, phase: &str, r: &store::Record) {
        assert_eq!(self.record().phase, phase);
        assert!(
            !pacer_admission::has_reservation(&self.state.context.pacer_home, &r.transaction_id)
                .unwrap()
        );
        let actual = fs::read_to_string(self.state.registration()).unwrap();
        assert_eq!(
            &actual,
            if phase == "committed" {
                &self.state.managed
            } else {
                &self.state.original
            }
        );
        assert!(
            self.state.authority().sessions().iter().all(|s| self
                .state
                .authority()
                .reverify(s)
                .is_ok())
        );
    }
}
impl Drop for World {
    fn drop(&mut self) {
        self.runtime.stop();
        assert!(self.runtime.settled(Duration::from_secs(15)));
    }
}
