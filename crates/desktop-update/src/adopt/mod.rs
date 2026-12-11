//! Service adoption orchestration, ported from `adoption-service.ts`. The helper owns
//! registration changes, rollback and owner.json. No service-manager calls occur here.
pub mod native;
pub mod store;
use crate::deps::{Adapter, AdapterRequest, Clock, Gate, Hooks, Native, Session};
use crate::policy::Request;
use pacer_desktop_native::{
    adapter::{FrameKind, Installation, Outcome, Ownership},
    pipe::Handoff,
};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use store::Record;

pub fn unavailable() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "Verified desktop service adoption is unavailable",
    )
    .hint("Connect the supported signed desktop to the inspected service.")
}
fn lock<T>(v: &Mutex<T>) -> MutexGuard<'_, T> {
    v.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
pub struct Runtime {
    home: PathBuf,
    native: Arc<dyn Native>,
    adapter: Option<Arc<dyn Adapter>>,
    gate: Arc<dyn Gate>,
    clock: Arc<dyn Clock>,
    active: Mutex<HashMap<String, (Session, Arc<AtomicBool>)>>,
    jobs: (Mutex<usize>, Condvar),
    stopped: AtomicBool,
    turn: Mutex<()>,
    completed: Mutex<Vec<Installation>>,
    changed: Mutex<Vec<String>>,
}
struct Job {
    runtime: Arc<Runtime>,
    transaction: String,
}
impl Drop for Job {
    fn drop(&mut self) {
        lock(&self.runtime.active).remove(&self.transaction);
        let mut jobs = lock(&self.runtime.jobs.0);
        *jobs -= 1;
        self.runtime.jobs.1.notify_all();
    }
}
impl Runtime {
    pub fn new(
        home: PathBuf,
        native: Arc<dyn Native>,
        adapter: Option<Arc<dyn Adapter>>,
        gate: Arc<dyn Gate>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            home,
            native,
            adapter,
            gate,
            clock,
            active: Mutex::new(HashMap::new()),
            jobs: (Mutex::new(0), Condvar::new()),
            stopped: AtomicBool::new(false),
            turn: Mutex::new(()),
            completed: Mutex::new(Vec::new()),
            changed: Mutex::new(Vec::new()),
        })
    }
    pub fn capable(&self) -> bool {
        self.native.adoptions()
            && self
                .adapter
                .as_ref()
                .is_some_and(|a| a.capable("adopt") && a.capable("recover-adoption"))
    }
    fn change(&self, v: &Record, phase: &str, patch: Value) -> Result<Record, CoreError> {
        let next = store::change(&self.home, v, phase, patch)?;
        lock(&self.changed).push(next.installation_id.clone());
        Ok(next)
    }
    pub fn changes(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.changed))
    }
    pub fn completed(&self) -> Vec<Installation> {
        std::mem::take(&mut *lock(&self.completed))
    }
    pub fn pending(&self, id: &str) -> Result<bool, CoreError> {
        Ok(store::read(&self.home, id)?.is_some_and(|r| r.pending()))
    }
    pub fn adopt(&self, input: &Request) -> Result<Record, CoreError> {
        let _turn = lock(&self.turn);
        if self.stopped.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        if let Some(r) = store::replay_request(&self.home, input, "adopt")? {
            return Ok(r);
        }
        if !self.capable() {
            return Err(unavailable());
        }
        let s = self
            .native
            .sessions()
            .into_iter()
            .find(|s| {
                s.installation.id == input.installation_id && s.boot_id == self.clock.boot_id()
            })
            .ok_or_else(unavailable)?;
        self.native.reverify(&s)?;
        if !self.live(&s) || self.stopped.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        let authority = self.native.inspect_adoption(&s)?;
        // Consent comes from the verified native authority, never extra wire fields.
        if authority.target != s.installation || !authority.permits(&s) {
            return Err(unavailable());
        }
        let r = store::begin(&self.home, input, authority)?;
        lock(&self.changed).push(r.installation_id.clone());
        Ok(r)
    }
    pub fn cancel(&self, input: &Request) -> Result<Record, CoreError> {
        let _turn = lock(&self.turn);
        if self.stopped.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        let r = store::cancel(&self.home, input)?;
        self.gate.release(&r.transaction_id)?;
        lock(&self.changed).push(r.installation_id.clone());
        Ok(r)
    }
    fn cancel_waiting(&self, v: &Record) -> Result<(), CoreError> {
        if let Some(current) = store::read(&self.home, &v.installation_id)?
            && current.phase == "waiting"
            && current.transaction_id == v.transaction_id
        {
            self.change(&current, "cancelled", json!({}))?;
            self.gate.release(&current.transaction_id)?;
        }
        Ok(())
    }
    pub fn start(&self) -> Result<(), CoreError> {
        let _turn = lock(&self.turn);
        for v in store::list(&self.home)? {
            if v.phase == "waiting" {
                self.cancel_waiting(&v)?;
            }
        }
        Ok(())
    }
    fn live(&self, s: &Session) -> bool {
        self.native.sessions().contains(s)
    }
    pub fn tick(self: &Arc<Self>) -> Result<(), CoreError> {
        let _turn = lock(&self.turn);
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        for mut v in store::list(&self.home)?.into_iter().filter(Record::pending) {
            let session = self.native.sessions().into_iter().find(|s| {
                s.boot_id == self.clock.boot_id()
                    && s.installation.app_path == v.authority.target.app_path
                    && s.installation.pacer_home == v.authority.target.pacer_home
            });
            if let Some((original, cancel)) = lock(&self.active).get(&v.transaction_id) {
                if !self.live(original) {
                    cancel.store(true, Ordering::SeqCst);
                }
                continue;
            }
            if v.phase == "waiting" {
                let Some(s) = session else {
                    self.cancel_waiting(&v)?;
                    continue;
                };
                if !v.authority.permits(&s) || self.native.reverify(&s).is_err() {
                    self.cancel_waiting(&v)?;
                    continue;
                }
                let (reserved, blockers) = self.gate.reserve(&v.transaction_id)?;
                let current =
                    store::read(&self.home, &v.installation_id)?.ok_or_else(unavailable)?;
                if current.transaction_id != v.transaction_id || current.phase != "waiting" {
                    if reserved {
                        self.gate.release(&v.transaction_id)?;
                    }
                    continue;
                }
                if !reserved {
                    self.change(&current, "waiting", json!({"blockers":blockers}))?;
                    continue;
                }
                if self.stopped.load(Ordering::SeqCst)
                    || !self.live(&s)
                    || !current.authority.permits(&s)
                {
                    self.cancel_waiting(&current)?;
                    continue;
                }
                v = self.change(&current, "reserved", json!({"blockers":[]}))?;
                self.launch(v, s, false)?;
            } else if let Some(s) = session
                && self.capable()
            {
                self.native.reverify(&s)?;
                self.launch(v, s, true)?;
            }
        }
        Ok(())
    }
    fn launch(self: &Arc<Self>, v: Record, s: Session, recovery: bool) -> Result<(), CoreError> {
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&self.active).insert(v.transaction_id.clone(), (s.clone(), cancel.clone()));
        *lock(&self.jobs.0) += 1;
        let job = Job {
            runtime: self.clone(),
            transaction: v.transaction_id.clone(),
        };
        // Job's drop guard also handles spawn failure and panics. Never releases authority.
        std::thread::Builder::new()
            .name("desktop-adoption".into())
            .spawn(move || {
                let runtime = job.runtime.clone();
                runtime.run(&v, &s, recovery, &cancel);
                drop(job);
            })
            .map_err(|_| unavailable())?;
        Ok(())
    }
    fn run(&self, v: &Record, s: &Session, recovery: bool, cancel: &AtomicBool) {
        let mut pre_handoff = None;
        let result = (|| -> Result<(), CoreError> {
            let adapter = self.adapter.as_ref().ok_or_else(unavailable)?;
            let req = if recovery {
                AdapterRequest::RecoverAdoption {
                    installation_id: v.installation_id.clone(),
                    revision: v.revision,
                    transaction_id: v.transaction_id.clone(),
                }
            } else {
                AdapterRequest::Adopt {
                    installation_id: v.installation_id.clone(),
                    revision: v.revision,
                    transaction_id: v.transaction_id.clone(),
                    target: v.authority.target.clone(),
                }
            };
            let mut progress = |_, _| {};
            let mut authorize = |prepared: &pacer_desktop_native::pipe::Prepared| {
                let current =
                    store::read(&self.home, &v.installation_id)?.ok_or_else(unavailable)?;
                if self.stopped.load(Ordering::SeqCst)
                    || current.phase != "reserved"
                    || current.transaction_id != v.transaction_id
                    || !current.authority.permits(s)
                    || !self.live(s)
                {
                    return Ok(false);
                }
                self.native.reverify(s)?;
                if self.stopped.load(Ordering::SeqCst) || !self.live(s) {
                    return Ok(false);
                }
                self.native.authorize_adoption(s, &current, prepared)
            };
            let authorization_failed = AtomicBool::new(false);
            let mut authorized = || {
                let persisted = (|| {
                    let current = store::read(&self.home, &v.installation_id)?
                        .filter(|r| r.phase == "reserved" && r.transaction_id == v.transaction_id)
                        .ok_or_else(unavailable)?;
                    self.change(&current, "installing", json!({}))
                })();
                if persisted.is_err() {
                    authorization_failed.store(true, Ordering::SeqCst);
                    cancel.store(true, Ordering::SeqCst);
                }
            };
            let result = adapter.run(
                &req,
                Hooks {
                    cancel,
                    on_progress: &mut progress,
                    authorize: &mut authorize,
                    on_authorized: &mut authorized,
                },
            );
            if authorization_failed.load(Ordering::SeqCst) {
                return Err(unavailable());
            }
            let frame = match result {
                Ok(f) => f,
                Err(f) => {
                    if !recovery && f.handoff == Handoff::None {
                        pre_handoff = Some(f.reason.message());
                    }
                    return Err(unavailable());
                }
            };
            let FrameKind::Outcome(outcome) = frame.kind else {
                return Err(unavailable());
            };
            let current = store::read(&self.home, &v.installation_id)?
                .filter(|r| r.transaction_id == v.transaction_id)
                .ok_or_else(unavailable)?;
            if outcome == Outcome::RecoveryFailed {
                self.change(&current,"recovery-failed",json!({"error":{"code":"recovery_failed","message":"Desktop service adoption requires recovery"}}))?;
                return Ok(());
            }
            let (installation, attempted) =
                self.native.verify_adoption_outcome(&current, outcome)?;
            let mut same = installation.clone();
            same.id.clone_from(&v.authority.target.id);
            same.ownership = v.authority.target.ownership;
            if same != v.authority.target
                || (outcome == Outcome::Committed
                    && (!attempted
                        || installation.ownership != Ownership::Managed
                        || installation.id == v.installation_id))
                || (outcome == Outcome::Restored
                    && (installation.ownership != Ownership::Attached
                        || installation.id != v.installation_id))
            {
                return Err(unavailable());
            }
            let current = if outcome == Outcome::Committed && current.phase != "verifying" {
                self.change(&current, "verifying", json!({}))?
            } else {
                current
            };
            let next = self.change(
                &current,
                if outcome == Outcome::Committed {
                    "committed"
                } else {
                    "restored"
                },
                json!({"resultingInstallationId":installation.id,"error":null,"blockers":[]}),
            )?;
            self.gate.release(&next.transaction_id)?;
            lock(&self.completed).push(installation);
            Ok(())
        })();
        if result.is_err() {
            let Ok(Some(current)) = store::read(&self.home, &v.installation_id) else {
                return;
            };
            if current.transaction_id != v.transaction_id || !current.pending() {
                return;
            }
            if let Some(message) = pre_handoff {
                if self
                    .change(
                        &current,
                        "cancelled",
                        json!({"error":{"code":"pre_handoff","message":message}}),
                    )
                    .is_ok()
                {
                    let _ = self.gate.release(&v.transaction_id);
                }
            } else {
                let _=self.change(&current,"recovery-failed",json!({"error":{"code":"handoff_uncertain","message":"Retain the adoption reservation for native recovery"}}));
            }
        }
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for (_, c) in lock(&self.active).values() {
            c.store(true, Ordering::SeqCst);
        }
    }
    pub fn settled(&self, timeout: Duration) -> bool {
        let (jobs, result) = self
            .jobs
            .1
            .wait_timeout_while(lock(&self.jobs.0), timeout, |n| *n > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(jobs);
        !result.timed_out()
    }
    pub fn status(&self, id: &str, status: &mut Value) -> Result<(), CoreError> {
        let adopted = store::read(&self.home, id)?;
        let current = if adopted.as_ref().is_none_or(|r| !r.pending()) && self.capable() {
            self.native
                .sessions()
                .iter()
                .find(|s| {
                    s.installation.id == id
                        && s.installation.ownership == Ownership::Attached
                        && s.boot_id == self.clock.boot_id()
                })
                .and_then(|s| self.native.inspect_adoption(s).ok())
        } else {
            None
        };
        if let Some(source) = current
            .as_ref()
            .or_else(|| adopted.as_ref().map(|r| &r.authority))
        {
            status["adoption"] = json!({"phase":adopted.as_ref().map_or("available",|r|r.phase.as_str()),"revision":adopted.as_ref().map_or_else(||status["revision"].as_u64().unwrap_or(0),|r|r.revision),"previousInstallationId":id,"resultingInstallationId":adopted.as_ref().and_then(|r|r.resulting_installation_id.as_ref()),"currentServiceExecutable":source.old_service_executable,"replacementServiceExecutable":source.new_service_executable,"serviceLabel":source.target.service_label,"port":source.target.port,"blockers":adopted.as_ref().map_or_else(Vec::new,|r|r.blockers.clone()),"error":adopted.as_ref().and_then(|r|r.error.as_ref())});
        }
        if let Some(r) = adopted
            && r.pending()
        {
            status["actions"] = if r.phase == "waiting" {
                json!(["adoptCancel"])
            } else {
                json!([])
            };
        } else if current.is_none()
            && let Some(actions) = status["actions"].as_array_mut()
        {
            actions.retain(|a| a != "adopt");
        }
        Ok(())
    }
}
