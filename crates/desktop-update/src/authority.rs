//! The production native authority (`NativeControlBridge` in
//! `src/update/desktop/native-provider.ts`, including service adoption): it admits verified
//! desktops to the channel, publishes ready desktop sessions to the update state machine,
//! answers the helper's requests during an install, authorises installs and proves outcomes.
//!
//! The channel (`pacer_desktop_native::channel`) has already checked the peer's uid, code
//! signature and incarnation, the hello and the request grammar and sequence; this module
//! decides what a request means for the update record and the native transaction.
use crate::deps::{Native, Session};
use crate::installation::{self, Context};
use crate::native_tx::{self, NativeTx, ServiceLaunch, denied};
use crate::record::{self, Phase, UpdateRecord};
use pacer_desktop_native::ProcessIdentity;
use pacer_desktop_native::adapter::{Binding, Installation, Outcome, Ownership};
use pacer_desktop_native::channel::{self, Channel, DesktopAdmission, Refusal, Reply};
use pacer_desktop_native::control::{Hello, Request};
use pacer_desktop_native::peer::{CodeIdentity, Role, VerifiedPeer, process_details};
use pacer_desktop_native::pipe::Prepared;
use pacer_foundation::api::CoreError;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Admissions waiting for their connection's `registered` (a handshake that fails after
/// admission leaves one behind; they expire).
const PENDING_TTL: Duration = Duration::from_secs(30);

struct Pending {
    installation: Installation,
    ticket: Option<Value>,
    adoption: Option<Value>,
    recovery_installation_id: Option<String>,
    at: Instant,
}

struct Connection {
    role: Role,
    process: ProcessIdentity,
    session_id: String,
    client_id: String,
    installation: Option<Installation>,
    ticket: Option<Value>,
    adoption: Option<Value>,
    recovery_installation_id: Option<String>,
    ready: bool,
    proof: Option<Value>,
    adoption_proof: Option<Value>,
    maintenance: Option<String>,
    /// The verified session the state machine sees, once ready.
    published: Option<Session>,
}

/// What the authority needs from the service.
pub struct Config {
    pub context: Context,
    pub service: ProcessIdentity,
    /// This service's own executable (`serviceExecutable`).
    pub executable: PathBuf,
    pub version: String,
    pub code: Arc<dyn CodeIdentity>,
    /// `verifyService`: with `true`, also the process coverage of an install.
    pub verify_service: Arc<dyn Fn(bool) -> bool + Send + Sync>,
    /// The launch intent that started this service, if a managed install did.
    pub service_launch: Option<ServiceLaunch>,
}

#[cfg(feature = "test-seams")]
pub type EffectTransport =
    dyn Fn(u64, &str, Option<&Binding>, Option<&Value>) -> Result<(), Refusal> + Send + Sync;

pub struct Authority {
    config: Config,
    #[cfg(feature = "test-seams")]
    effects: Option<Arc<EffectTransport>>,
    pending: Mutex<HashMap<String, Pending>>,
    connections: Mutex<HashMap<u64, Connection>>,
    process_details:
        Arc<dyn Fn(u32) -> Option<pacer_desktop_native::peer::ProcessDetails> + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn refuse<T>(_: T) -> Refusal {
    Refusal("request refused")
}

fn ack(request: &Request) -> Value {
    json!({"schema":1,"kind":"ack","action":request.kind,"binding":request.body.get("binding")})
}

impl Authority {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            #[cfg(feature = "test-seams")]
            effects: None,
            process_details: Arc::new(process_details),
            pending: Mutex::new(HashMap::new()),
            connections: Mutex::new(HashMap::new()),
        })
    }

    /// Inject only process metadata, below the production authority protocol.
    #[cfg(feature = "test-seams")]
    pub fn with_process_reader(
        config: Config,
        reader: Arc<
            dyn Fn(u32) -> Option<pacer_desktop_native::peer::ProcessDetails> + Send + Sync,
        >,
        effects: Arc<EffectTransport>,
    ) -> Arc<Self> {
        let mut authority = Self::new(config);
        if let Some(inner) = Arc::get_mut(&mut authority) {
            inner.process_details = reader;
            inner.effects = Some(effects);
        }
        authority
    }

    pub(super) fn adoption_effect(
        &self,
        channel: &Channel,
        id: u64,
        kind: &'static str,
        binding: Option<&Binding>,
        plan: Option<&Value>,
    ) -> Result<(), CoreError> {
        #[cfg(feature = "test-seams")]
        if let Some(effects) = &self.effects {
            return effects(id, kind, binding, plan).map_err(|_| denied());
        }
        channel
            .effect_with_plan(id, kind, binding, plan)
            .map_err(|_| denied())
    }

    fn pacer_home(&self) -> &Path {
        &self.config.context.pacer_home
    }

    fn verify_bundle(&self, app: &Path) -> Result<(), CoreError> {
        installation::verify_bundle(self.config.code.as_ref(), app)
    }

    fn verify_service(&self, coverage: bool) -> Result<(), CoreError> {
        if (self.config.verify_service)(coverage) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    fn has_reservation(&self, transaction_id: &str) -> bool {
        pacer_admission::has_reservation(self.pacer_home(), transaction_id).unwrap_or(false)
    }

    /// The desktop is still the same signed incarnation (pid re-read around the check).
    fn verify_desktop(&self, process: &ProcessIdentity) -> Result<(), CoreError> {
        let before = (self.process_details)(process.pid).ok_or_else(denied)?;
        if before.identity != *process
            || !self.config.code.check_process(&before, None, Role::Desktop)
            || (self.process_details)(process.pid).as_ref() != Some(&before)
        {
            return Err(denied());
        }
        Ok(())
    }

    fn release_reservation(&self, transaction_id: &str) -> Result<(), CoreError> {
        pacer_admission::release(self.pacer_home(), transaction_id).map_err(|_| denied())
    }

    /// The session the state machine sees for a ready connection (`publish`): a launched
    /// desktop speaks for the transaction's original target until its outcome is proven.
    fn publish(&self, connection: &mut Connection) -> Result<(), CoreError> {
        let installation = connection.installation.clone().ok_or_else(denied)?;
        if connection.role != Role::Desktop {
            return Err(denied());
        }
        if connection.published.is_none() {
            let installation = if let Some(id) = &connection.recovery_installation_id {
                self.recovery_adoption(id, &connection.process)?
                    .source()
                    .target
                    .clone()
            } else if let Some(plan) = &connection.adoption {
                crate::adopt::store::read(
                    self.pacer_home(),
                    plan["installationId"].as_str().ok_or_else(denied)?,
                )?
                .ok_or_else(denied)?
                .authority
                .target
            } else {
                match &connection.ticket {
                    Some(ticket) => {
                        let tx = native_tx::read(
                            self.pacer_home(),
                            ticket["installationId"].as_str().unwrap_or_default(),
                            ticket["transactionId"].as_str().unwrap_or_default(),
                        )?;
                        tx.target
                    }
                    None => installation,
                }
            };
            connection.published = Some(Session {
                installation,
                desktop_client_id: connection.client_id.clone(),
                session_id: connection.session_id.clone(),
                boot_id: connection.process.boot_id.clone(),
                desktop: connection.process.clone(),
                service: self.config.service.clone(),
            });
        }
        Ok(())
    }

    fn connection_of(&self, session: &Session) -> Option<u64> {
        lock(&self.connections)
            .iter()
            .find(|(_, c)| c.ready && c.published.as_ref() == Some(session))
            .map(|(id, _)| *id)
    }

    fn desktop_ready(&self, id: u64, request: &Request) -> Result<Value, CoreError> {
        let body = &request.body;
        if body.get("serviceVersion").and_then(Value::as_str) != Some(self.config.version.as_str())
        {
            return Err(denied());
        }
        if lock(&self.connections)
            .get(&id)
            .is_some_and(|c| c.adoption.is_some())
        {
            return self.adoption_ready(id, request);
        }
        if body.get("adoptionProof").is_some_and(|p| !p.is_null()) {
            return Err(denied());
        }
        let proof = body.get("proof").filter(|p| !p.is_null()).cloned();
        let (ticket, process, session_id) = {
            let connections = lock(&self.connections);
            let c = connections.get(&id).ok_or_else(denied)?;
            if c.role != Role::Desktop {
                return Err(denied());
            }
            (c.ticket.clone(), c.process.clone(), c.session_id.clone())
        };
        let verified = match (&ticket, proof) {
            (Some(ticket), Some(proof)) => {
                let service = json!(self.config.service);
                if !native_tx::readiness_proof(&proof)
                    || proof["desktop"] != json!(process)
                    || proof["service"] != service
                    || proof["installationId"] != ticket["installationId"]
                    || proof["transactionId"] != ticket["transactionId"]
                    || proof["nativeSessionId"].as_str() != Some(session_id.as_str())
                    || proof["desktopVersion"] != ticket["desktopVersion"]
                    || proof["serviceVersion"] != ticket["serviceVersion"]
                {
                    return Err(denied());
                }
                native_tx::verify_launch(self.pacer_home(), ticket, &process)?;
                Some(proof)
            }
            (None, None) => None,
            _ => return Err(denied()),
        };
        let mut connections = lock(&self.connections);
        let c = connections.get_mut(&id).ok_or_else(denied)?;
        // Ready (and its proof) only once the session is published: a failed publish leaves
        // nothing for `query-readiness` to report.
        self.publish(c)?;
        c.proof = verified;
        c.ready = true;
        Ok(json!({"schema":1,"kind":"ready","sequence":request.sequence}))
    }

    /// `authorized`: a transaction the service granted, still reserved unless finished.
    fn authorized(&self, binding: &Binding) -> Result<NativeTx, CoreError> {
        let transaction_id = binding.transaction_id.as_deref().ok_or_else(denied)?;
        let tx = native_tx::read(self.pacer_home(), &binding.installation_id, transaction_id)?;
        if tx.authorization.is_none()
            || tx.record.transaction_id.as_deref() != Some(transaction_id)
            || binding.revision > tx.record.revision
        {
            return Err(denied());
        }
        if tx.target.ownership == Ownership::Managed
            && !self.has_reservation(transaction_id)
            && !matches!(tx.state(), "committed" | "restored")
        {
            return Err(denied());
        }
        Ok(tx)
    }

    fn helper_context(&self, binding: &Binding) -> Result<Value, CoreError> {
        let session = self
            .sessions()
            .into_iter()
            .find(|s| s.installation.id == binding.installation_id);
        let value = record::read(self.pacer_home(), &binding.installation_id)?;
        // Progress and configuration advance the revision while a check or download runs;
        // a context without a transaction grants nothing.
        if binding.transaction_id.is_none()
            && (binding.revision > value.revision
                || (binding.revision != value.revision
                    && !matches!(value.phase, Phase::Checking | Phase::Downloading)))
        {
            return Err(denied());
        }
        let context = |target: &Value, session_id: &Value, desktop: &Value, transaction: Value| {
            json!({
                "schema": 1,
                "binding": binding,
                "target": target,
                "nativeSessionId": session_id,
                "desktop": desktop,
                "service": self.config.service,
                "serviceVersion": self.config.version,
                "serviceExecutable": self.config.executable,
                "protocol": 3,
                "admissionProtocol": 1,
                "stateCompatible": true,
                "transaction": transaction,
            })
        };
        if let Some(transaction_id) = binding.transaction_id.as_deref() {
            if value.transaction_id.as_deref() != Some(transaction_id)
                || binding.revision > value.revision
            {
                return Err(denied());
            }
            let prepared = self
                .pacer_home()
                .join("desktop-updates/native")
                .join(&binding.installation_id)
                .join(transaction_id)
                .join("prepared.json");
            if value.phase != Phase::Reserved || session.is_none() || prepared.exists() {
                let tx =
                    native_tx::read(self.pacer_home(), &binding.installation_id, transaction_id)
                        .or_else(|_| {
                            native_tx::read_cleanup(
                                self.pacer_home(),
                                &binding.installation_id,
                                transaction_id,
                            )
                        })?;
                return Ok(context(
                    &json!(tx.target),
                    &tx.manifest["nativeSessionId"],
                    &tx.manifest["oldDesktop"],
                    json!({"reservationId": transaction_id, "journalSha256": tx.digest, "authorized": tx.authorization.is_some()}),
                ));
            }
            if session
                .as_ref()
                .is_some_and(|s| s.installation.ownership == Ownership::Managed)
                && !self.has_reservation(transaction_id)
            {
                return Err(denied());
            }
        }
        let session = session.ok_or_else(denied)?;
        self.reverify(&session)?;
        let transaction = binding.transaction_id.as_ref().map_or(
            Value::Null,
            |tx| json!({"reservationId": tx, "journalSha256": null, "authorized": false}),
        );
        Ok(context(
            &json!(session.installation),
            &json!(session.session_id),
            &json!(session.desktop),
            transaction,
        ))
    }

    fn query_readiness(&self, request: &Request) -> Result<Value, CoreError> {
        let installation_id = request.body["installationId"].as_str().unwrap_or_default();
        let transaction_id = request.body["transactionId"].as_str().unwrap_or_default();
        let tx = native_tx::read(self.pacer_home(), installation_id, transaction_id)?;
        if tx.authorization.is_none() {
            return Err(denied());
        }
        let connections = lock(&self.connections);
        Ok(connections
            .values()
            .filter(|c| c.ready)
            .filter_map(|c| c.proof.as_ref())
            .find(|p| {
                p["installationId"].as_str() == Some(installation_id)
                    && p["transactionId"].as_str() == Some(transaction_id)
            })
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn observe_launch(&self, request: &Request, tx: &NativeTx) -> Value {
        let binding = request.binding.as_ref();
        let launch_id = request.body["launchId"].as_str().unwrap_or_default();
        if let Some(launch) = &self.config.service_launch
            && launch.evidence["launchId"].as_str() == Some(launch_id)
            && binding.is_some_and(|b| {
                launch.installation_id == b.installation_id
                    && Some(launch.transaction_id.as_str()) == b.transaction_id.as_deref()
            })
        {
            return launch.evidence.clone();
        }
        let intent = tx.steps().iter().find(|s| {
            s["action"]["kind"] == json!("launch")
                && s["action"]["launchId"].as_str() == Some(launch_id)
        });
        let connections = lock(&self.connections);
        let found = connections.values().find(|c| {
            c.ticket.as_ref().is_some_and(|t| {
                t["launchId"].as_str() == Some(launch_id)
                    && t["transactionId"].as_str()
                        == binding.and_then(|b| b.transaction_id.as_deref())
            })
        });
        match (found, intent) {
            (Some(c), Some(intent)) => json!({
                "role": "desktop",
                "release": intent["action"]["release"],
                "launchId": launch_id,
                "process": c.process,
                "nativeSessionId": c.session_id,
                "version": c.installation.as_ref().map(|i| i.version.clone()),
            }),
            _ => Value::Null,
        }
    }

    fn desktops(&self, installation_id: &str) -> Vec<(u64, ProcessIdentity, Option<String>)> {
        lock(&self.connections)
            .iter()
            .filter(|(_, c)| {
                c.role == Role::Desktop
                    && c.installation
                        .as_ref()
                        .is_some_and(|i| i.id == installation_id)
            })
            .map(|(id, c)| (*id, c.process.clone(), c.maintenance.clone()))
            .collect()
    }

    fn set_maintenance(&self, id: u64, value: Option<String>) {
        if let Some(c) = lock(&self.connections).get_mut(&id) {
            c.maintenance = value;
        }
    }

    /// The helper requests of an install (`handle`, helper role).
    fn helper_request(&self, request: &Request, channel: &Channel) -> Result<Reply, CoreError> {
        if request.kind.starts_with("adoption-") {
            return self.adoption_request(request, channel);
        }
        match request.kind.as_str() {
            "helper-context" => {
                let binding = request.binding.as_ref().ok_or_else(denied)?;
                return Ok(Reply::Frame(self.helper_context(binding)?));
            }
            "query-readiness" => return Ok(Reply::Frame(self.query_readiness(request)?)),
            "observe-launch"
            | "suppress-lifecycle"
            | "shutdown-desktop"
            | "shutdown-service"
            | "release-reservation" => {}
            // Service adoption (S4.13), fixture cleanup (live harness) and anything else.
            _ => return Err(denied()),
        }
        let binding = request.binding.as_ref().ok_or_else(denied)?;
        let tx = if request.kind == "release-reservation" {
            native_tx::read_cleanup(
                self.pacer_home(),
                &binding.installation_id,
                binding.transaction_id.as_deref().ok_or_else(denied)?,
            )?
        } else {
            self.authorized(binding)?
        };
        if request.kind == "observe-launch" {
            return Ok(Reply::Frame(self.observe_launch(request, &tx)));
        }
        let transaction_id = binding.transaction_id.clone().ok_or_else(denied)?;
        let desktops = self.desktops(&binding.installation_id);
        if matches!(
            request.kind.as_str(),
            "suppress-lifecycle" | "shutdown-desktop" | "shutdown-service"
        ) {
            self.verify_service(true)?;
        }
        let expected: Option<ProcessIdentity> = request
            .body
            .get("expected")
            .and_then(|e| serde_json::from_value(e.clone()).ok());
        match request.kind.as_str() {
            "suppress-lifecycle" => {
                for (id, _, _) in &desktops {
                    channel
                        .effect(*id, "maintenance", Some(binding))
                        .map_err(|_| denied())?;
                    self.set_maintenance(*id, Some(transaction_id.clone()));
                }
            }
            "shutdown-desktop" => {
                let (id, _, maintenance) = desktops
                    .iter()
                    .find(|(_, p, _)| Some(p) == expected.as_ref())
                    .ok_or_else(denied)?;
                if maintenance.as_deref() != Some(transaction_id.as_str()) {
                    return Err(denied());
                }
                channel
                    .effect(*id, "shutdown", Some(binding))
                    .map_err(|_| denied())?;
            }
            "shutdown-service" => {
                if tx.target.ownership != Ownership::Managed
                    || expected.as_ref() != Some(&self.config.service)
                {
                    return Err(denied());
                }
                return Ok(Reply::FrameThenShutdown(ack(request)));
            }
            _ => {
                // release-reservation
                if binding.revision > tx.record.revision {
                    return Err(denied());
                }
                if tx.authorization.is_none() {
                    self.verify_bundle(Path::new(&tx.target.app_path))?;
                    installation::verify(&self.config.context, &tx.target)?;
                } else {
                    let proof = tx.proof().ok_or_else(denied)?;
                    let proven = lock(&self.connections)
                        .values()
                        .any(|c| c.ready && c.proof.as_ref() == Some(proof));
                    if self.has_reservation(&transaction_id) && !proven {
                        return Err(denied());
                    }
                    for (id, _, maintenance) in &desktops {
                        if maintenance.as_deref() == Some(transaction_id.as_str()) {
                            channel
                                .effect(*id, "resume", Some(binding))
                                .map_err(|_| denied())?;
                            self.set_maintenance(*id, None);
                        }
                    }
                }
                if tx.target.ownership == Ownership::Managed {
                    self.release_reservation(&transaction_id)?;
                }
            }
        }
        Ok(Reply::Frame(ack(request)))
    }

    /// Admits a desktop hello (`accept`, desktop branch): its executable is the bundle's,
    /// the bundle is signed, its installation inspects cleanly and matches its version, and
    /// a launch ticket names an authorised launch intent for this exact process.
    fn admit(&self, peer: &VerifiedPeer, hello: &Hello) -> Result<DesktopAdmission, Refusal> {
        let executable = peer.executable.to_string_lossy();
        if !executable.ends_with(".app/Contents/MacOS/pacer") {
            return Err(Refusal("verifyPeer"));
        }
        let app = peer
            .executable
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or(Refusal("verifyPeer"))?;
        self.verify_bundle(app)
            .map_err(|_| Refusal("verifyBundle"))?;
        let installation = installation::inspect(&self.config.context, app)
            .map_err(|_| Refusal("inspectInstallation"))?;
        if hello.version != installation.version {
            return Err(Refusal("version mismatch"));
        }
        let mut recovery_installation_id = None;
        if hello.ticket.is_none() && hello.adoption.is_none() {
            let records: Vec<_> = crate::adopt::store::list(self.pacer_home())
                .map_err(refuse)?
                .into_iter()
                .filter(|r| {
                    r.pending()
                        && r.authority.target.app_path == installation.app_path
                        && r.authority.boot_id != peer.process.boot_id
                })
                .collect();
            if records.len() > 1 {
                return Err(Refusal("pending adoption count > 1"));
            }
            if let Some(record) = records.first() {
                let tx = self
                    .recovery_adoption(&record.installation_id, &peer.process)
                    .map_err(refuse)?;
                let mut actual = installation.clone();
                actual.id.clone_from(&tx.source().target.id);
                actual.ownership = tx.source().target.ownership;
                if actual != tx.source().target {
                    return Err(Refusal("adoption/ticket verification"));
                }
                recovery_installation_id = Some(record.installation_id.clone());
            }
        }
        let mut session_id = uuid::Uuid::new_v4().to_string();
        if let Some(plan) = &hello.adoption {
            let (_, selected) = crate::adopt::native::verify_launch(
                self.pacer_home(),
                plan,
                &peer.process,
                &self.config.service,
                &self.config.executable,
                &self.config.version,
            )
            .map_err(refuse)?;
            if selected["installationId"] != installation.id {
                return Err(Refusal("adoption/ticket verification"));
            }
            session_id = selected["launchId"]
                .as_str()
                .ok_or(Refusal("adoption/ticket verification"))?
                .to_owned();
        }
        if let Some(ticket) = &hello.ticket {
            native_tx::verify_launch(self.pacer_home(), ticket, &peer.process)
                .map_err(|_| Refusal("adoption/ticket verification"))?;
            if ticket["service"] != json!(self.config.service) {
                return Err(Refusal("adoption/ticket verification"));
            }
            session_id = ticket["nativeSessionId"]
                .as_str()
                .ok_or(Refusal("adoption/ticket verification"))?
                .to_owned();
        }
        let value = serde_json::to_value(&installation).map_err(refuse)?;
        let mut pending = lock(&self.pending);
        pending.retain(|_, p| p.at.elapsed() < PENDING_TTL);
        // One live admission per session id: a second desktop with the same ticket is refused.
        if pending.contains_key(&session_id)
            || lock(&self.connections)
                .values()
                .any(|c| c.session_id == session_id)
        {
            return Err(Refusal("adoption/ticket verification"));
        }
        pending.insert(
            session_id.clone(),
            Pending {
                installation,
                ticket: hello.ticket.clone(),
                adoption: hello.adoption.clone(),
                recovery_installation_id,
                at: Instant::now(),
            },
        );
        Ok(DesktopAdmission {
            session_id: Some(session_id),
            installation: Some(value),
        })
    }
}

impl channel::Authority for Authority {
    fn admit_desktop(
        &self,
        peer: &VerifiedPeer,
        hello: &Hello,
    ) -> Result<DesktopAdmission, Refusal> {
        self.admit(peer, hello)
    }

    fn registered(&self, session: &channel::Session) {
        let pending = if session.role == Role::Desktop {
            match lock(&self.pending).remove(&session.session_id) {
                Some(p) => Some(p),
                // A desktop the authority did not admit gets no state, so every request fails.
                None => return,
            }
        } else {
            None
        };
        let (installation, ticket, adoption, recovery_installation_id) =
            pending.map_or((None, None, None, None), |p| {
                (
                    Some(p.installation),
                    p.ticket,
                    p.adoption,
                    p.recovery_installation_id,
                )
            });
        let maintenance = ticket
            .as_ref()
            .and_then(|t| t["transactionId"].as_str().map(str::to_owned));
        lock(&self.connections).insert(
            session.connection,
            Connection {
                role: session.role,
                process: session.process.clone(),
                session_id: session.session_id.clone(),
                client_id: session.client_id.clone(),
                installation,
                recovery_installation_id,
                adoption,
                ticket,
                ready: false,
                proof: None,
                adoption_proof: None,
                maintenance,
                published: None,
            },
        );
    }

    fn closed(&self, connection: u64) {
        lock(&self.connections).remove(&connection);
    }

    fn handle(
        &self,
        session: &channel::Session,
        request: &Request,
        channel: &Channel,
    ) -> Result<Reply, Refusal> {
        let id = session.connection;
        let role = lock(&self.connections)
            .get(&id)
            .map(|c| c.role)
            .ok_or(Refusal("request refused"))?;
        match (role, request.kind.as_str()) {
            (Role::Desktop, "desktop-ready") => self
                .desktop_ready(id, request)
                .map(Reply::Frame)
                .map_err(refuse),
            // Ops, snapshots and events over the native socket are the desktop's
            // `native-socket` build only; the release desktop uses HTTP for them.
            (Role::Desktop, _) => Err(Refusal("request refused")),
            (Role::Helper, _) => {
                self.verify_service(false).map_err(refuse)?;
                self.helper_request(request, channel).map_err(refuse)
            }
            _ => Err(Refusal("request refused")),
        }
    }
}

impl Native for Authority {
    fn sessions(&self) -> Vec<Session> {
        lock(&self.connections)
            .values()
            .filter(|c| c.ready)
            .filter_map(|c| c.published.clone())
            .collect()
    }

    /// `reverify`: the desktop is still the same signed incarnation, its bundle is signed,
    /// its installation (or launch ticket) still holds, and the service is still itself.
    fn reverify(&self, session: &Session) -> Result<(), CoreError> {
        let id = self.connection_of(session).ok_or_else(denied)?;
        let (ticket, installation, process) = {
            let connections = lock(&self.connections);
            let c = connections.get(&id).ok_or_else(denied)?;
            (c.ticket.clone(), c.installation.clone(), c.process.clone())
        };
        self.verify_desktop(&session.desktop)?;
        self.verify_bundle(Path::new(&session.installation.app_path))?;
        let adoption = lock(&self.connections)
            .get(&id)
            .and_then(|c| c.adoption.clone());
        if let Some(plan) = adoption {
            let (tx, _) = crate::adopt::native::verify_launch(
                self.pacer_home(),
                &plan,
                &process,
                &self.config.service,
                &self.config.executable,
                &self.config.version,
            )?;
            let installation = installation.ok_or_else(denied)?;
            let actual =
                installation::inspect(&self.config.context, Path::new(&installation.app_path))?;
            if actual != installation || session.installation != tx.source().target {
                return Err(denied());
            }
        } else if let Some(recovery_id) = lock(&self.connections)
            .get(&id)
            .and_then(|c| c.recovery_installation_id.clone())
        {
            let tx = self.recovery_adoption(&recovery_id, &process)?;
            if session.installation != tx.source().target {
                return Err(denied());
            }
            installation::verify(&self.config.context, &installation.ok_or_else(denied)?)?;
        } else if let Some(ticket) = ticket {
            let tx = native_tx::verify_launch(self.pacer_home(), &ticket, &process)?;
            let installation = installation.ok_or_else(denied)?;
            let actual =
                installation::inspect(&self.config.context, Path::new(&installation.app_path))?;
            if actual != installation || session.installation != tx.target {
                return Err(denied());
            }
        } else {
            installation::verify(&self.config.context, &session.installation)?;
        }
        self.verify_service(false)?;
        if self.connection_of(session).is_none() || session.service != self.config.service {
            return Err(denied());
        }
        Ok(())
    }

    fn adoptions(&self) -> bool {
        true
    }
    fn inspect_adoption(
        &self,
        session: &Session,
    ) -> Result<crate::adopt::store::Authority, CoreError> {
        self.inspect_adoption_authority(session)
    }
    fn authorize_adoption(
        &self,
        session: &Session,
        record: &crate::adopt::store::Record,
        prepared: &Prepared,
    ) -> Result<bool, CoreError> {
        self.grant_adoption(session, record, prepared)
    }
    fn verify_adoption_outcome(
        &self,
        record: &crate::adopt::store::Record,
        outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        self.adoption_outcome(record, outcome)
    }

    fn installs(&self) -> bool {
        true
    }

    /// `authorizeInstall`: the prepared frame matches the durable journal and manifest, which
    /// match this live session, its requester and this service; then the grant is written.
    fn authorize_install(&self, session: &Session, prepared: &Prepared) -> Result<bool, CoreError> {
        self.reverify(session)?;
        self.verify_service(true)?;
        let binding = &prepared.frame.binding;
        let transaction_id = binding.transaction_id.as_deref().ok_or_else(denied)?;
        if prepared.reservation_id != transaction_id {
            return Err(denied());
        }
        let tx = native_tx::read(self.pacer_home(), &binding.installation_id, transaction_id)?;
        if *binding != tx.binding
            || prepared.journal_sha256 != tx.digest
            || tx.target != session.installation
            || tx.native_session_id() != session.session_id
            || tx.manifest["oldDesktop"] != json!(session.desktop)
            || tx.manifest["oldService"] != json!(session.service)
            || tx.record.requested_by.as_deref() != Some(session.desktop_client_id.as_str())
            || tx.record.requester_boot_id.as_deref() != Some(session.boot_id.as_str())
            || Path::new(tx.old_service_executable()) != self.config.executable
        {
            return Err(denied());
        }
        if session.installation.ownership == Ownership::Managed
            && !self.has_reservation(transaction_id)
        {
            return Err(denied());
        }
        native_tx::grant(&tx)?;
        Ok(true)
    }

    /// `verifyOutcome`: the journal reached the outcome, and a fresh, ready desktop of the
    /// expected version presented the journal's own readiness proof. An install that never
    /// started is proven by the unchanged installation instead.
    fn verify_outcome(
        &self,
        session: &Session,
        record: &UpdateRecord,
        outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        let transaction_id = record.transaction_id.as_deref().ok_or_else(denied)?;
        let expected_state = match outcome {
            Outcome::Committed => "committed",
            Outcome::Restored => "restored",
            Outcome::RecoveryFailed => return Err(denied()),
        };
        let tx =
            native_tx::read_cleanup(self.pacer_home(), &record.installation_id, transaction_id)?;
        if tx.state() != expected_state {
            return Err(denied());
        }
        if tx.authorization.is_none() {
            self.verify_bundle(Path::new(&tx.target.app_path))?;
            installation::verify(&self.config.context, &tx.target)?;
            self.verify_service(true)?;
            if outcome != Outcome::Restored || tx.target.id != session.installation.id {
                return Err(denied());
            }
            return Ok((tx.target, false));
        }
        let proof = tx.proof().ok_or_else(denied)?.clone();
        let (id, verified, installation) = {
            let connections = lock(&self.connections);
            let (id, c) = connections
                .iter()
                .find(|(_, c)| c.ready && c.proof.as_ref() == Some(&proof))
                .ok_or_else(denied)?;
            (
                *id,
                c.published.clone().ok_or_else(denied)?,
                c.installation.clone().ok_or_else(denied)?,
            )
        };
        self.reverify(&verified)?;
        let version = match outcome {
            Outcome::Committed => record.candidate.as_ref().map(|c| c.version.as_str()),
            _ => Some(session.installation.version.as_str()),
        };
        if installation.id != session.installation.id
            || Some(installation.version.as_str()) != version
        {
            return Err(denied());
        }
        // The proof ends this launch capability: later commands use the verified baseline.
        let mut connections = lock(&self.connections);
        let c = connections.get_mut(&id).ok_or_else(denied)?;
        c.ticket = None;
        c.maintenance = None;
        c.published = None;
        self.publish(c)?;
        Ok((installation, true))
    }
}

#[cfg(test)]
#[path = "tests/authority.rs"]
mod tests;

#[path = "adopt/authority.rs"]
mod adoption;
