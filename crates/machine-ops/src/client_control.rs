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
#[path = "client_control/tests.rs"]
mod tests;
