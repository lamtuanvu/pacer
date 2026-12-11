//! A protocol-level helper and recording manager. No process or manager tool is spawned.
//! This fixture exercises the service transaction against real private records and admission.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
use pacer_desktop_native::{
    IDENTIFIERS, ProcessIdentity,
    adapter::{
        AdapterFrame, Arch, Binding, FrameKind, Installation, Outcome, Ownership,
        install_authorization,
    },
    journal,
    pipe::{Handoff, Prepared},
};
use pacer_desktop_update::{
    Request,
    adopt::{self, native, store},
    deps::*,
};
use pacer_foundation::api::CoreError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
pub const ID: &str = "attached-installation";
pub const MANAGED: &str = "managed-installation";
pub fn private(path: &Path, bytes: &[u8]) {
    // Model helper atomic durable record replacement, including crash-seam recovery.
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes).unwrap();
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
    fs::File::open(&temp).unwrap().sync_all().unwrap();
    fs::rename(temp, path).unwrap();
    fs::File::open(path.parent().unwrap())
        .unwrap()
        .sync_all()
        .unwrap();
}
pub fn value(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
pub fn process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        birth: "birth".into(),
        boot_id: "boot".into(),
    }
}
pub struct Clock;
impl pacer_desktop_update::deps::Clock for Clock {
    fn now_s(&self) -> f64 {
        1_800_000_000.0
    }
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
    fn boot_id(&self) -> String {
        "boot".into()
    }
}
/// The injected service-manager seam. This type has no executable lookup or OS backend.
pub struct RecordingManager {
    pub registration: PathBuf,
    pub owner: PathBuf,
    pub calls: Mutex<Vec<String>>,
    pub healthy: AtomicBool,
    pub fail_new: AtomicBool,
    pub process: Mutex<ProcessIdentity>,
}
impl RecordingManager {
    fn switch(&self, executable: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("switch:{executable}"));
        // Preserve all old args and environment, as the helper's registration transform does.
        let mut def = value(&self.registration);
        def["argv"][0] = json!(executable);
        private(&self.registration, &serde_json::to_vec(&def).unwrap());
    }
    fn launch(&self, managed: bool) -> bool {
        self.calls.lock().unwrap().push(
            if managed {
                "launch:managed"
            } else {
                "launch:original"
            }
            .into(),
        );
        let healthy = !managed || !self.fail_new.load(Ordering::SeqCst);
        self.healthy.store(healthy, Ordering::SeqCst);
        *self.process.lock().unwrap() = process(if managed { 30 } else { 31 });
        healthy
    }
}
pub struct Native {
    pub source: Mutex<store::Authority>,
    pub sessions: Mutex<Vec<Session>>,
    pub manager: Arc<RecordingManager>,
    pub deny_proof: AtomicBool,
}
impl pacer_desktop_update::deps::Native for Native {
    fn sessions(&self) -> Vec<Session> {
        self.sessions.lock().unwrap().clone()
    }
    fn reverify(&self, s: &Session) -> Result<(), CoreError> {
        if self.sessions().contains(s) {
            Ok(())
        } else {
            Err(adopt::unavailable())
        }
    }
    fn adoptions(&self) -> bool {
        true
    }
    fn inspect_adoption(&self, _: &Session) -> Result<store::Authority, CoreError> {
        Ok(self.source.lock().unwrap().clone())
    }
    fn authorize_adoption(
        &self,
        s: &Session,
        r: &store::Record,
        p: &Prepared,
    ) -> Result<bool, CoreError> {
        self.reverify(s)?;
        let tx = native::read(
            Path::new(&r.authority.target.pacer_home),
            ID,
            &r.transaction_id,
            false,
        )?;
        if tx.record != *r
            || tx.source() != &*self.source.lock().unwrap()
            || tx.binding != p.frame.binding
            || tx.digest != p.journal_sha256
            || p.reservation_id != r.transaction_id
        {
            return Err(adopt::unavailable());
        }
        if !pacer_admission::has_reservation(
            Path::new(&r.authority.target.pacer_home),
            &r.transaction_id,
        )
        .unwrap()
        {
            return Err(adopt::unavailable());
        }
        native::grant(&tx)?;
        Ok(true)
    }
    fn verify_adoption_outcome(
        &self,
        r: &store::Record,
        outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        let tx = native::read(
            Path::new(&r.authority.target.pacer_home),
            ID,
            &r.transaction_id,
            true,
        )?;
        let managed = outcome == Outcome::Committed;
        let expected = if managed { "committed" } else { "restored" };
        let proof = tx.proof().ok_or_else(adopt::unavailable)?;
        if self.deny_proof.load(Ordering::SeqCst)
            || tx.state() != expected
            || !self.manager.healthy.load(Ordering::SeqCst)
            || proof["service"] != json!(*self.manager.process.lock().unwrap())
            || proof["branch"] != if managed { "managed" } else { "original" }
        {
            return Err(adopt::unavailable());
        }
        let mut i = r.authority.target.clone();
        if managed {
            i.id = MANAGED.into();
            i.ownership = Ownership::Managed;
        }
        Ok((i, true))
    }
}
type Pause = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

pub struct Helper {
    pub home: PathBuf,
    pub manager: Arc<RecordingManager>,
    pub requests: Mutex<Vec<String>>,
    pub crash: AtomicBool,
    pub authorization_fault: AtomicBool,
    pub pause: Mutex<Option<Pause>>,
}
impl Helper {
    pub fn dir(&self, r: &store::Record) -> PathBuf {
        self.home
            .join("desktop-updates/native")
            .join(ID)
            .join(&r.transaction_id)
    }
    pub fn prepare(&self, r: &store::Record, binding: &Binding) -> native::Transaction {
        let dir = self.dir(r);
        fs::create_dir_all(&dir).unwrap();
        for p in [
            &dir,
            &dir.parent().unwrap().to_path_buf(),
            &dir.parent().unwrap().parent().unwrap().to_path_buf(),
        ] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let receipt = r
            .receipts
            .iter()
            .find(|x| x.action == "adopt" && x.transaction_id == r.transaction_id)
            .unwrap();
        let asset = |name: &str, bytes: &[u8]| json!({"relativePath":name,"sha256":format!("{:x}", Sha256::digest(bytes))});
        let old = fs::read(&self.manager.registration).unwrap();
        let mut new = value(&self.manager.registration);
        new["argv"][0] = json!(r.authority.new_service_executable);
        let new = serde_json::to_vec(&new).unwrap();
        private(&dir.join("old-registration"), &old);
        private(&dir.join("new-registration"), &new);
        private(&dir.join("pacer-update-helper"), b"recording helper");
        let manifest = json!({"schema":1,"transactionKind":"adoption","binding":binding,"source":r.authority,"request":{"requestId":receipt.request_id,"fingerprint":receipt.fingerprint},"expectedNewInstallationId":MANAGED,"managedLaunchId":"a".repeat(64),"originalLaunchId":"b".repeat(64),"oldRegistration":asset("old-registration",&old),"newRegistration":asset("new-registration",&new),"recoveryJob":{"label":"dev.pacer.test.adoption-recovery","helper":asset("pacer-update-helper",b"recording helper")}});
        private(
            &dir.join("adoption-prepared.json"),
            &serde_json::to_vec(&manifest).unwrap(),
        );
        let digest = journal::read_record(&dir, "adoption-prepared.json")
            .unwrap()
            .1;
        let j = json!({"schema":1,"transactionKind":"adoption","revision":0,"manifestSha256":digest,"state":"prepared","authorization":null,"steps":[],"verificationStarted":null,"restorationStarted":null,"restorationHistory":[],"verificationProof":null,"restorationProof":null,"unchangedRegistration":null,"error":null});
        private(
            &dir.join("adoption-journal.json"),
            &serde_json::to_vec(&j).unwrap(),
        );
        native::read(&self.home, ID, &r.transaction_id, false).unwrap()
    }
    pub fn persist(&self, r: &store::Record, j: &Value) {
        private(
            &self.dir(r).join("adoption-journal.json"),
            &serde_json::to_vec(j).unwrap(),
        );
    }
    fn finish(&self, r: &store::Record, tx: &native::Transaction, recovery: bool) -> Outcome {
        let managed = !recovery && self.manager.launch(true);
        if !managed {
            self.manager.switch(&r.authority.old_service_executable);
            assert!(self.manager.launch(false));
        }
        let outcome = if managed {
            Outcome::Committed
        } else {
            Outcome::Restored
        };
        let mut j = value(&tx.dir.join("adoption-journal.json"));
        j["revision"] = json!(4);
        j["state"] = json!(if managed { "committed" } else { "restored" });
        let branch = if managed { "managed" } else { "original" };
        let launch = if managed {
            "a".repeat(64)
        } else {
            "b".repeat(64)
        };
        let service = self.manager.process.lock().unwrap().clone();
        j["steps"] = json!([{"action":{"kind":"launch-service","branch":branch,"launchId":launch},"intentRevision":3,"intentBootId":"boot","evidence":{"kind":"launched","branch":branch,"launch":{"role":"service","release":if managed {"candidate"} else {"old"},"launchId":launch,"process":service,"nativeSessionId":launch,"version":r.authority.service_version}}}]);
        j[if managed {
            "verificationProof"
        } else {
            "restorationProof"
        }] = json!({"installationId":ID,"transactionId":r.transaction_id,"resultingInstallationId":if managed {MANAGED} else {ID},"branch":branch,"desktop":r.authority.desktop,"nativeSessionId":r.authority.native_session_id,"desktopVersion":r.authority.target.version,"service":service,"serviceVersion":r.authority.service_version,"protocol":3,"desktopSignedIn":true,"validStateRead":true});
        self.persist(r, &j);
        if managed {
            private(&self.manager.owner, &serde_json::to_vec(&json!({"schema":1,"owner":"desktop","executable":r.authority.new_service_executable,"at":1800000000})).unwrap());
        }
        outcome
    }
}
impl Adapter for Helper {
    fn capable(&self, name: &str) -> bool {
        matches!(name, "adopt" | "recover-adoption")
    }
    fn run(&self, request: &AdapterRequest, hooks: Hooks<'_>) -> Result<AdapterFrame, Failure> {
        self.requests.lock().unwrap().push(request.name().into());
        if let Some((started, resume)) = self.pause.lock().unwrap().take() {
            started.send(()).unwrap();
            if resume.recv_timeout(Duration::from_secs(10)).is_err()
                || hooks.cancel.load(Ordering::SeqCst)
            {
                return Err(Failure::new(Reason::Cancelled));
            }
        }
        let r = store::read(&self.home, ID).unwrap().unwrap();
        let recovery = matches!(request, AdapterRequest::RecoverAdoption { .. });
        let tx = if recovery {
            native::read(&self.home, ID, &r.transaction_id, false).unwrap()
        } else {
            let binding = Binding::fresh(ID, Some(&r.transaction_id), r.revision).unwrap();
            let tx = self.prepare(&r, &binding);
            let prepared = Prepared {
                frame: AdapterFrame {
                    binding,
                    sequence: 1,
                    kind: FrameKind::Prepared {
                        reservation_id: r.transaction_id.clone(),
                        journal_sha256: tx.digest.clone(),
                    },
                },
                reservation_id: r.transaction_id.clone(),
                journal_sha256: tx.digest.clone(),
            };
            if !(hooks.authorize)(&prepared).unwrap_or(false) {
                return Err(Failure::new(Reason::Protocol));
            }
            let mut j = tx.journal.clone();
            j["state"] = json!("switching");
            j["authorization"] =
                install_authorization(&tx.binding, &r.transaction_id, &tx.digest).unwrap();
            self.persist(&r, &j);
            if self.authorization_fault.load(Ordering::SeqCst) {
                store::change(&self.home, &r, "recovery-failed", json!({})).unwrap();
            }
            (hooks.on_authorized)();
            if hooks.cancel.load(Ordering::SeqCst) {
                return Err(Failure {
                    reason: Reason::Cancelled,
                    handoff: Handoff::Uncertain,
                    before_frames: false,
                    data_folder: false,
                });
            }
            self.manager.switch(&r.authority.new_service_executable);
            if self.crash.swap(false, Ordering::SeqCst) {
                return Err(Failure {
                    reason: Reason::Closed,
                    handoff: Handoff::Uncertain,
                    before_frames: false,
                    data_folder: false,
                });
            }
            tx
        };
        let outcome = self.finish(&r, &tx, recovery);
        Ok(AdapterFrame {
            binding: tx.binding,
            sequence: 3,
            kind: FrameKind::Outcome(outcome),
        })
    }
}
pub struct World {
    pub home: tempfile::TempDir,
    pub runtime: Arc<adopt::Runtime>,
    pub native: Arc<Native>,
    pub helper: Arc<Helper>,
    pub manager: Arc<RecordingManager>,
    pub attempts: PathBuf,
}
impl World {
    pub fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = home.path().canonicalize().unwrap();
        let app = root.join("apps/Fixture.app");
        let target = Installation {
            id: ID.into(),
            app_path: app.display().to_string(),
            bundle_id: IDENTIFIERS.app.into(),
            owner_uid: u64::from(nix::unistd::getuid().as_raw()),
            arch: if cfg!(target_arch = "aarch64") {
                Arch::Aarch64
            } else {
                Arch::X86_64
            },
            pacer_home: root.display().to_string(),
            port: 43179,
            service_label: "dev.pacer.test.adoption".into(),
            ownership: Ownership::Attached,
            version: "1.0.0".into(),
        };
        let s = Session {
            installation: target.clone(),
            desktop_client_id: "client".into(),
            session_id: "session".into(),
            boot_id: "boot".into(),
            desktop: process(10),
            service: process(11),
        };
        let source = store::Authority {
            target,
            native_session_id: s.session_id.clone(),
            desktop_client_id: s.desktop_client_id.clone(),
            boot_id: s.boot_id.clone(),
            desktop: s.desktop.clone(),
            service: s.service.clone(),
            service_version: "1.0.0".into(),
            old_service_executable: root.join("bin/pacer").display().to_string(),
            new_service_executable: app.join("Contents/Resources/pacer").display().to_string(),
        };
        let manager = Arc::new(RecordingManager {
            registration: root.join("registration.json"),
            owner: root.join("owner.json"),
            calls: Mutex::new(vec![]),
            healthy: AtomicBool::new(true),
            fail_new: AtomicBool::new(false),
            process: Mutex::new(process(11)),
        });
        private(&manager.registration, &serde_json::to_vec(&json!({"argv":[source.old_service_executable,"serve","--port","43179"],"env":{"HOME":root,"PACER_HOME":root,"KEEP":"retained"}})).unwrap());
        private(&manager.owner, &serde_json::to_vec(&json!({"schema":1,"owner":"cli","executable":source.old_service_executable,"at":1})).unwrap());
        let attempts = root.join("running-attempts");
        private(&attempts, b"attempt-1:running\n");
        let native = Arc::new(Native {
            source: Mutex::new(source),
            sessions: Mutex::new(vec![s]),
            manager: manager.clone(),
            deny_proof: AtomicBool::new(false),
        });
        let helper = Arc::new(Helper {
            home: root.clone(),
            manager: manager.clone(),
            requests: Mutex::new(vec![]),
            crash: AtomicBool::new(false),
            authorization_fault: AtomicBool::new(false),
            pause: Mutex::new(None),
        });
        let runtime = adopt::Runtime::new(
            root.clone(),
            native.clone(),
            Some(helper.clone()),
            Arc::new(Admission(root)),
            Arc::new(Clock),
        );
        runtime.start().unwrap();
        Self {
            home,
            runtime,
            native,
            helper,
            manager,
            attempts,
        }
    }
    pub fn request(&self, id: &str, revision: u64) -> Request {
        Request {
            installation_id: ID.into(),
            request_id: id.into(),
            expect_revision: revision,
        }
    }
    pub fn begin(&self) -> store::Record {
        self.runtime.adopt(&self.request("adopt", 0)).unwrap()
    }
    pub fn tick(&self) {
        self.runtime.tick().unwrap();
        assert!(self.runtime.settled(Duration::from_secs(10)));
    }
    pub fn record(&self) -> store::Record {
        store::read(self.home.path(), ID).unwrap().unwrap()
    }
    pub fn reserved(&self) -> store::Record {
        let r = self.begin();
        assert!(
            Admission(self.home.path().into())
                .reserve(&r.transaction_id)
                .unwrap()
                .0
        );
        store::change(self.home.path(), &r, "reserved", json!({})).unwrap()
    }
    pub fn restart(&mut self) {
        self.runtime.stop();
        assert!(self.runtime.settled(Duration::from_secs(10)));
        self.runtime = adopt::Runtime::new(
            self.home.path().into(),
            self.native.clone(),
            Some(self.helper.clone()),
            Arc::new(Admission(self.home.path().into())),
            Arc::new(Clock),
        );
        self.runtime.start().unwrap();
    }
}
impl Drop for World {
    fn drop(&mut self) {
        self.runtime.stop();
        assert!(self.runtime.settled(Duration::from_secs(10)));
    }
}
