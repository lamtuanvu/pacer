//! The client control broker: bounded, in-memory workers and requests (S5.3).
//!
//! A page or desktop shell enrols a worker, receives a token and polls for actions that
//! another caller requested for it. State lives only in this process and is lost on restart
//! by design: an old token then fails `not_allowed`. Every call prunes first, so nothing
//! waits on a timer.
#![allow(clippy::result_large_err)]
use pacer_foundation::api::{Code, CoreError};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const PAGE_LEASE_MS: i64 = 60_000;
/// Longer than a page's: a hidden tab's timers may run once a minute.
const CANVAS_LEASE_MS: i64 = 150_000;
const CANVAS_WORKERS_MAX: usize = 32;
const WORKERS_MAX: usize = 64;
const REQUESTS_MAX: usize = 256;
const REQUEST_DEADLINE_MS: i64 = 30_000;
const KEEP_AFTER_DEADLINE_MS: i64 = 60_000;
const NATIVE_ONLY: [&str; 4] = ["window", "tray", "quit", "launch-at-login"];

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Pending,
    Claimed,
    Complete,
    Failed,
}

impl Status {
    fn text(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }

    fn open(self) -> bool {
        matches!(self, Self::Pending | Self::Claimed)
    }
}

struct Worker {
    kind: String,
    window: String,
    token: String,
    expires: i64,
    /// The canvas project it reports on; such a worker is no target for page actions.
    project: Option<String>,
    order: u64,
}

struct Request {
    client_id: String,
    action: Value,
    status: Status,
    deadline: i64,
    result: Option<Value>,
    error: Option<String>,
    order: u64,
}

#[derive(Default)]
struct Broker {
    workers: HashMap<String, Worker>,
    requests: HashMap<String, Request>,
    counter: u64,
}

static BROKERS: Mutex<Option<HashMap<PathBuf, Broker>>> = Mutex::new(None);

/// Runs `f` on the broker of `home`, after pruning at `now_s` (seconds).
pub fn with_broker<T>(
    home: &Path,
    now_s: f64,
    f: impl FnOnce(&mut BrokerHandle<'_>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let mut guard = BROKERS.lock().unwrap_or_else(PoisonError::into_inner);
    let broker = guard
        .get_or_insert_with(HashMap::new)
        .entry(home.to_path_buf())
        .or_default();
    let mut handle = BrokerHandle {
        broker,
        now: (now_s * 1000.0) as i64,
    };
    handle.prune();
    f(&mut handle)
}

pub struct BrokerHandle<'a> {
    broker: &'a mut Broker,
    now: i64,
}

fn random_hex(bytes: usize) -> Result<String, CoreError> {
    let mut buffer = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| CoreError::new(Code::Internal, "no OS random source"))?;
    Ok(hex::encode(buffer))
}

pub(crate) fn new_id() -> Result<String, CoreError> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CoreError::new(Code::Internal, "no OS random source"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// `canvas.report:<project id>` in `features`, for a main page.
fn report_project(window: &str, features: &[String]) -> Option<String> {
    if window != "main" {
        return None;
    }
    features.iter().find_map(|feature| {
        let id = feature.strip_prefix("canvas.report:")?;
        let valid = id.len() == 14
            && id.starts_with("cnv_")
            && id[4..]
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'));
        valid.then(|| id.to_owned())
    })
}

fn view(id: &str, request: &Request) -> Value {
    let mut out = json!({
        "request_id": id,
        "client_id": request.client_id,
        "action": request.action,
        "status": request.status.text(),
        "deadline": request.deadline,
    });
    if let Some(result) = &request.result {
        out["result"] = result.clone();
    }
    if let Some(error) = &request.error {
        out["error"] = Value::String(error.clone());
    }
    out
}

impl BrokerHandle<'_> {
    fn prune(&mut self) {
        let now = self.now;
        self.broker
            .workers
            .retain(|_, worker| worker.expires >= now);
        self.broker
            .requests
            .retain(|_, request| request.deadline + KEEP_AFTER_DEADLINE_MS >= now);
        for request in self.broker.requests.values_mut() {
            if request.deadline < now && request.status.open() {
                request.status = Status::Failed;
                request.error = Some("client_timeout".to_owned());
            }
        }
    }

    fn lease(worker: &Worker) -> i64 {
        if worker.project.is_some() {
            CANVAS_LEASE_MS
        } else {
            PAGE_LEASE_MS
        }
    }

    pub fn enroll(
        &mut self,
        kind: &str,
        window: &str,
        features: &[String],
    ) -> Result<Value, CoreError> {
        let project = report_project(window, features);
        let same: Vec<(&String, (i64, u64))> = self
            .broker
            .workers
            .iter()
            .filter(|(_, worker)| worker.project.is_some() == project.is_some())
            .map(|(id, worker)| (id, (worker.expires, worker.order)))
            .collect();
        let evict = if project.is_some() {
            (same.len() >= CANVAS_WORKERS_MAX)
                .then(|| same.iter().min_by_key(|(_, rank)| *rank))
                .flatten()
                .map(|(id, _)| (*id).clone())
        } else if same.len() >= WORKERS_MAX {
            return Err(CoreError::new(
                Code::Conflict,
                "Too many client control workers",
            ));
        } else {
            None
        };
        if let Some(id) = evict {
            self.broker.workers.remove(&id);
        }
        let client_id = new_id()?;
        let token = random_hex(32)?;
        self.broker.counter += 1;
        let lease = if project.is_some() {
            CANVAS_LEASE_MS
        } else {
            PAGE_LEASE_MS
        };
        self.broker.workers.insert(
            client_id.clone(),
            Worker {
                kind: kind.to_owned(),
                window: window.to_owned(),
                token: token.clone(),
                expires: self.now + lease,
                project,
                order: self.broker.counter,
            },
        );
        Ok(json!({"client_id": client_id, "worker_token": token}))
    }

    /// Checks the token in constant time and renews the lease.
    fn authorize(&mut self, client_id: &str, token: &str) -> Result<(), CoreError> {
        let rejected = || CoreError::new(Code::NotAllowed, "Client control credential rejected");
        let now = self.now;
        let worker = self
            .broker
            .workers
            .get_mut(client_id)
            .ok_or_else(rejected)?;
        if !same_token(token, &worker.token) {
            return Err(rejected());
        }
        worker.expires = now + Self::lease(worker);
        Ok(())
    }

    pub fn targets(&self) -> Value {
        let mut rows: Vec<(&String, &Worker)> = self
            .broker
            .workers
            .iter()
            .filter(|(_, worker)| worker.project.is_none())
            .collect();
        rows.sort_by_key(|(_, worker)| worker.order);
        Value::Array(
            rows.into_iter()
                .map(|(id, worker)| {
                    json!({"client_id": id, "kind": worker.kind, "window": worker.window})
                })
                .collect(),
        )
    }

    fn busy(&self, client_id: &str) -> bool {
        self.broker
            .requests
            .values()
            .any(|request| request.client_id == client_id && request.status.open())
    }

    pub fn request(&mut self, client_id: &str, action: Value) -> Result<Value, CoreError> {
        let Some(worker) = self
            .broker
            .workers
            .get(client_id)
            .filter(|worker| worker.project.is_none())
        else {
            return Err(CoreError::new(Code::NotFound, "Client is unavailable")
                .hint("Use client.control.targets to choose a connected client."));
        };
        let kind = action.get("type").and_then(Value::as_str).unwrap_or("");
        if worker.window == "tray" && kind == "navigate" {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Navigation requires a main page target",
            )
            .hint(
                "Select a main target to preserve unsaved-form confirmation; use pacer open to launch a screen.",
            ));
        }
        if worker.kind != "desktop" && NATIVE_ONLY.contains(&kind) {
            return Err(CoreError::new(
                Code::NotAllowed,
                "A native desktop client is required",
            ));
        }
        if self.broker.requests.len() >= REQUESTS_MAX || self.busy(client_id) {
            return Err(CoreError::new(
                Code::Conflict,
                "Client has an outstanding action",
            ));
        }
        let id = new_id()?;
        self.broker.counter += 1;
        let request = Request {
            client_id: client_id.to_owned(),
            action,
            status: Status::Pending,
            deadline: self.now + REQUEST_DEADLINE_MS,
            result: None,
            error: None,
            order: self.broker.counter,
        };
        let reply = view(&id, &request);
        self.broker.requests.insert(id, request);
        Ok(reply)
    }

    /// Internal canvas lane: only the canvas owner creates these requests.
    pub fn report_pages(&self, project: &str) -> Vec<String> {
        let mut pages = self
            .broker
            .workers
            .iter()
            .filter(|(_, w)| w.project.as_deref() == Some(project))
            .collect::<Vec<_>>();
        pages.sort_by_key(|(_, w)| w.order);
        pages.into_iter().map(|(id, _)| id.clone()).collect()
    }
    pub fn request_report(
        &mut self,
        mut action: Value,
        timeout_ms: i64,
    ) -> Result<String, CoreError> {
        let project = action["project"].as_str().unwrap_or_default();
        if self
            .broker
            .requests
            .values()
            .filter(|r| {
                r.action["type"] == "canvas.report"
                    && r.action["project"] == project
                    && r.status == Status::Pending
            })
            .count()
            >= 32
        {
            return Err(
                CoreError::new(Code::Conflict, "Too many reports are waiting")
                    .hint("Try again when some have finished."),
            );
        }
        let id = new_id()?;
        self.broker.counter += 1;
        action["timeout_ms"] = json!(timeout_ms);
        self.broker.requests.insert(
            id.clone(),
            Request {
                client_id: String::new(),
                action,
                status: Status::Pending,
                deadline: self.now + timeout_ms,
                result: None,
                error: None,
                order: self.broker.counter,
            },
        );
        Ok(id)
    }
    pub fn authorize_report(&mut self, id: &str, token: &str) -> Result<(), CoreError> {
        let owner = self
            .broker
            .requests
            .get(id)
            .ok_or_else(missing)?
            .client_id
            .clone();
        self.authorize(&owner, token)?;
        let r = self.broker.requests.get(id).ok_or_else(missing)?;
        if r.status != Status::Claimed || r.action["type"] != "canvas.report" {
            return Err(CoreError::new(
                Code::Conflict,
                "Client request is not awaiting a report",
            ));
        }
        Ok(())
    }
    pub fn unclaimed_report(&self, id: &str) -> bool {
        self.broker.requests.get(id).is_some_and(|r| {
            r.status == Status::Pending
                && r.action["type"] == "canvas.report"
                && !self.broker.requests.values().any(|other| {
                    other.status == Status::Claimed
                        && other.action["type"] == "canvas.report"
                        && other.action["project"] == r.action["project"]
                })
        })
    }
    pub fn drop_silent_reports(&mut self, project: &str, since_ms: i64) {
        self.broker.workers.retain(|_, w| {
            w.project.as_deref() != Some(project) || w.expires - CANVAS_LEASE_MS > since_ms
        });
    }
    pub fn forget_report(&mut self, id: &str) {
        if self
            .broker
            .requests
            .get(id)
            .is_some_and(|r| r.action["type"] == "canvas.report")
        {
            self.broker.requests.remove(id);
        }
    }

    pub fn claim(&mut self, client_id: &str, token: &str) -> Result<Value, CoreError> {
        self.authorize(client_id, token)?;
        let next = self
            .broker
            .requests
            .iter()
            .filter(|(_, request)| {
                request.status == Status::Pending
                    && if request.action["type"] == "canvas.report" {
                        self.broker
                            .workers
                            .get(client_id)
                            .and_then(|w| w.project.as_deref())
                            .is_some_and(|p| request.action["project"] == p)
                    } else {
                        request.client_id == client_id
                    }
            })
            .min_by_key(|(_, request)| request.order)
            .map(|(id, _)| id.clone());
        let Some(id) = next else {
            return Ok(Value::Null);
        };
        let request = self.broker.requests.get_mut(&id).ok_or_else(missing)?;
        if request.action["type"] == "canvas.report" {
            request.client_id = client_id.into();
            request.action["timeout_ms"] = json!((request.deadline - self.now).max(1));
        }
        request.status = Status::Claimed;
        Ok(view(&id, request))
    }

    pub fn complete(
        &mut self,
        request_id: &str,
        token: &str,
        result: Option<Value>,
        error: Option<&str>,
    ) -> Result<Value, CoreError> {
        let owner = self
            .broker
            .requests
            .get(request_id)
            .ok_or_else(missing)?
            .client_id
            .clone();
        self.authorize(&owner, token)?;
        let request = self
            .broker
            .requests
            .get_mut(request_id)
            .ok_or_else(missing)?;
        if request.status != Status::Claimed {
            return Err(CoreError::new(
                Code::Conflict,
                "Client request is not awaiting acknowledgment",
            ));
        }
        match error {
            Some(error) => {
                request.status = Status::Failed;
                request.error = Some(error.to_owned());
            }
            None => {
                request.status = Status::Complete;
                request.result = result;
            }
        }
        Ok(view(request_id, request))
    }

    #[cfg(test)]
    fn workers_alive(&self, ids: &[&str]) -> Vec<bool> {
        ids.iter()
            .map(|id| self.broker.workers.contains_key(*id))
            .collect()
    }

    pub fn result(&self, request_id: &str) -> Result<Value, CoreError> {
        let request = self.broker.requests.get(request_id).ok_or_else(missing)?;
        Ok(view(request_id, request))
    }
}

/// Whether a worker of `home` is enrolled in the Rust broker.
pub fn knows_worker(home: &Path, now_s: f64, client_id: &str) -> bool {
    with_broker(home, now_s, |b| {
        Ok(b.broker.workers.contains_key(client_id))
    })
    .unwrap_or(false)
}

/// Whether a request of `home` is held by the Rust broker.
pub fn knows_request(home: &Path, now_s: f64, request_id: &str) -> bool {
    with_broker(home, now_s, |b| {
        Ok(b.broker.requests.contains_key(request_id))
    })
    .unwrap_or(false)
}

/// Compares without stopping at the first difference; a length mismatch is a mismatch.
fn same_token(given: &str, stored: &str) -> bool {
    let (a, b) = (given.as_bytes(), stored.as_bytes());
    let mut diff = u8::from(a.len() != b.len());
    for (index, byte) in b.iter().enumerate() {
        diff |= a.get(index).copied().unwrap_or(0) ^ byte;
    }
    std::hint::black_box(diff) == 0
}

fn missing() -> CoreError {
    CoreError::new(Code::NotFound, "Client action expired or does not exist")
}

/// `action` without keys its type does not define.
pub fn normalize_action(action: &Map<String, Value>) -> Value {
    let kind = action.get("type").and_then(Value::as_str).unwrap_or("");
    let field = match kind {
        "theme.set" => Some("value"),
        "navigate" => Some("route"),
        "window" | "tray" => Some("action"),
        "launch-at-login" => Some("enabled"),
        _ => None,
    };
    let mut out = Map::new();
    out.insert("type".into(), Value::String(kind.to_owned()));
    if let Some(key) = field
        && let Some(value) = action.get(key)
    {
        out.insert(key.into(), value.clone());
    }
    Value::Object(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn home(name: &str) -> PathBuf {
        PathBuf::from(format!("/nonexistent-broker-test/{name}"))
    }

    fn enroll(home: &Path, now: f64, kind: &str, window: &str) -> (String, String) {
        let reply = with_broker(home, now, |b| b.enroll(kind, window, &[])).unwrap();
        (
            reply["client_id"].as_str().unwrap().to_owned(),
            reply["worker_token"].as_str().unwrap().to_owned(),
        )
    }

    #[test]
    fn a_wrong_token_is_refused_and_the_request_stays_pending() {
        let home = home("wrong-token");
        let (id, token) = enroll(&home, 100.0, "app", "main");
        let action = json!({"type": "theme.get"});
        let request = with_broker(&home, 100.0, |b| b.request(&id, action)).unwrap();
        let rid = request["request_id"].as_str().unwrap().to_owned();
        let bad = "0".repeat(64);
        let error = with_broker(&home, 101.0, |b| b.claim(&id, &bad)).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
        let seen = with_broker(&home, 101.0, |b| b.result(&rid)).unwrap();
        assert_eq!(seen["status"], "pending");
        let claimed = with_broker(&home, 101.0, |b| b.claim(&id, &token)).unwrap();
        assert_eq!(claimed["status"], "claimed");
    }

    #[test]
    fn a_claimed_request_never_completed_times_out() {
        let home = home("timeout");
        let (id, token) = enroll(&home, 100.0, "app", "main");
        let rid = with_broker(&home, 100.0, |b| b.request(&id, json!({"type": "quit"})))
            .map(|v| v["request_id"].clone());
        // A web page may not quit: the request was refused, so nothing was stored.
        assert!(rid.is_err());
        let request = with_broker(&home, 100.0, |b| {
            b.request(&id, json!({"type": "theme.get"}))
        })
        .unwrap();
        let rid = request["request_id"].as_str().unwrap().to_owned();
        with_broker(&home, 101.0, |b| b.claim(&id, &token)).unwrap();
        let seen = with_broker(&home, 131.0, |b| b.result(&rid)).unwrap();
        assert_eq!(seen["status"], "failed");
        assert_eq!(seen["error"], "client_timeout");
        // Past the keep window the request is gone.
        let gone = with_broker(&home, 200.0, |b| b.result(&rid)).unwrap_err();
        assert_eq!(gone.code, Code::NotFound);
    }

    #[test]
    fn the_worker_cap_makes_the_next_enrol_a_conflict() {
        let home = home("cap");
        for _ in 0..WORKERS_MAX {
            enroll(&home, 100.0, "app", "main");
        }
        let error = with_broker(&home, 100.0, |b| b.enroll("app", "main", &[])).unwrap_err();
        assert_eq!(error.code, Code::Conflict);
        // A lease that ran out frees its slot.
        let ok = with_broker(&home, 200.0, |b| b.enroll("app", "main", &[]));
        assert!(ok.is_ok());
    }

    #[test]
    fn canvas_workers_live_longer_and_are_no_target() {
        let home = home("canvas");
        let features = vec!["canvas.report:cnv_abcdefghij".to_owned()];
        let reply = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
        let id = reply["client_id"].as_str().unwrap().to_owned();
        assert_eq!(
            with_broker(&home, 100.0, |b| Ok(b.targets())).unwrap(),
            json!([])
        );
        let error = with_broker(&home, 100.0, |b| {
            b.request(&id, json!({"type": "theme.get"}))
        })
        .unwrap_err();
        assert_eq!(error.code, Code::NotFound);
        // 149 s on: a page worker (60 s) would be gone, a canvas worker (150 s) is not.
        let (page, _) = enroll(&home, 100.0, "app", "main");
        let alive = with_broker(&home, 249.0, |b| Ok(b.workers_alive(&[&id, &page]))).unwrap();
        assert_eq!(alive, vec![true, false]);
        let gone = with_broker(&home, 251.0, |b| Ok(b.workers_alive(&[&id]))).unwrap();
        assert_eq!(gone, vec![false]);
    }

    #[test]
    fn tokens_are_random_hex_and_state_is_per_home() {
        let one = home("tokens-1");
        let (a, ta) = enroll(&one, 1.0, "app", "main");
        let (_, tb) = enroll(&one, 1.0, "app", "main");
        assert_eq!(ta.len(), 64);
        assert_ne!(ta, tb);
        let other = home("tokens-2");
        let error = with_broker(&other, 1.0, |b| b.claim(&a, &ta)).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
        assert!(same_token(&ta, &ta) && !same_token(&ta, &tb) && !same_token(&ta, "x"));
    }

    fn request_for(home: &Path, now: f64, id: &str, action: Value) -> Result<Value, CoreError> {
        with_broker(home, now, |b| b.request(id, action))
    }

    #[test]
    fn navigation_is_refused_for_a_tray_and_native_actions_for_a_page() {
        let home = home("refusals");
        let (tray, _) = enroll(&home, 1.0, "desktop", "tray");
        let nav = json!({"type": "navigate", "route": "/x"});
        let error = request_for(&home, 1.0, &tray, nav).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
        assert!(error.hint.is_some());
        let (app, _) = enroll(&home, 1.0, "app", "main");
        for kind in ["window", "tray", "quit", "launch-at-login"] {
            let error = request_for(&home, 1.0, &app, json!({"type": kind})).unwrap_err();
            assert_eq!(error.code, Code::NotAllowed, "{kind}");
            assert_eq!(error.message, "A native desktop client is required");
        }
        let (desktop, _) = enroll(&home, 1.0, "desktop", "main");
        assert!(request_for(&home, 1.0, &desktop, json!({"type": "quit"})).is_ok());
        let unknown = request_for(&home, 1.0, "nobody", json!({"type": "theme.get"}));
        assert_eq!(unknown.unwrap_err().code, Code::NotFound);
    }

    #[test]
    fn one_open_request_per_client_and_a_global_cap() {
        let home = home("caps");
        let (id, token) = enroll(&home, 1.0, "app", "main");
        let theme = json!({"type": "theme.get"});
        let first = request_for(&home, 1.0, &id, theme.clone()).unwrap();
        let busy = request_for(&home, 1.0, &id, theme.clone()).unwrap_err();
        assert_eq!(busy.code, Code::Conflict);
        // Once it completes the client takes another.
        with_broker(&home, 1.0, |b| b.claim(&id, &token)).unwrap();
        let rid = first["request_id"].as_str().unwrap().to_owned();
        with_broker(&home, 1.0, |b| b.complete(&rid, &token, None, None)).unwrap();
        assert!(request_for(&home, 1.0, &id, theme.clone()).is_ok());
        // 256 stored requests (completed ones count until pruned) make the next one a conflict.
        let home = self::home("caps-256");
        let workers: Vec<(String, String)> = (0..WORKERS_MAX)
            .map(|_| enroll(&home, 1.0, "app", "main"))
            .collect();
        for _ in 0..REQUESTS_MAX / WORKERS_MAX {
            for (c, t) in &workers {
                let sent = request_for(&home, 1.0, c, theme.clone()).unwrap();
                let rid = sent["request_id"].as_str().unwrap().to_owned();
                with_broker(&home, 1.0, |b| b.claim(c, t)).unwrap();
                with_broker(&home, 1.0, |b| b.complete(&rid, t, None, None)).unwrap();
            }
        }
        let error = request_for(&home, 1.0, &workers[0].0, theme).unwrap_err();
        assert_eq!(error.code, Code::Conflict);
    }

    #[test]
    fn claim_and_complete_renew_the_lease_and_reject_misuse() {
        let home = home("renew");
        let (id, token) = enroll(&home, 100.0, "app", "main");
        assert_eq!(
            with_broker(&home, 150.0, |b| b.claim(&id, &token)).unwrap(),
            Value::Null
        );
        // Renewed at 150 s: still enrolled at 200 s (a 60 s lease from 100 s would be gone).
        let theme = json!({"type": "theme.get"});
        let sent = request_for(&home, 200.0, &id, theme).unwrap();
        let rid = sent["request_id"].as_str().unwrap().to_owned();
        // Complete before a claim is a conflict; a wrong token is not_allowed and changes nothing.
        let early = with_broker(&home, 200.0, |b| b.complete(&rid, &token, None, None));
        assert_eq!(early.unwrap_err().code, Code::Conflict);
        with_broker(&home, 200.0, |b| b.claim(&id, &token)).unwrap();
        let bad = "f".repeat(64);
        let error = with_broker(&home, 200.0, |b| b.complete(&rid, &bad, None, None)).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
        assert_eq!(
            with_broker(&home, 200.0, |b| b.result(&rid)).unwrap()["status"],
            "claimed"
        );
        let done = with_broker(&home, 200.0, |b| {
            b.complete(&rid, &token, None, Some("client_failed"))
        })
        .unwrap();
        assert_eq!(
            (done["status"].clone(), done["error"].clone()),
            (json!("failed"), json!("client_failed"))
        );
        let again = with_broker(&home, 200.0, |b| b.complete(&rid, &token, None, None));
        assert_eq!(again.unwrap_err().code, Code::Conflict);
        let missing = with_broker(&home, 200.0, |b| b.complete("none", &token, None, None));
        assert_eq!(missing.unwrap_err().code, Code::NotFound);
    }

    #[test]
    fn the_oldest_canvas_worker_is_evicted_at_the_cap() {
        let home = home("evict");
        let mut ids = Vec::new();
        for i in 0..CANVAS_WORKERS_MAX {
            let features = vec![format!(
                "canvas.report:cnv_abcdefghi{}",
                (b'a' + (i % 20) as u8) as char
            )];
            let r = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
            ids.push(r["client_id"].as_str().unwrap().to_owned());
        }
        // Equal expiry: the first enrolled goes.
        let features = vec!["canvas.report:cnv_abcdefghij".to_owned()];
        let new = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
        let alive = with_broker(&home, 100.0, |b| {
            Ok(b.workers_alive(&ids.iter().map(String::as_str).collect::<Vec<_>>()))
        })
        .unwrap();
        assert!(!alive[0] && alive[1..].iter().all(|a| *a));
        assert!(knows_worker(
            &home,
            100.0,
            new["client_id"].as_str().unwrap()
        ));
        assert!(!knows_worker(&home, 100.0, "other"));
    }
}
