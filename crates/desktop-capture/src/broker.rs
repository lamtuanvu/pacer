//! The capture broker (`src/desktop/capture-broker.ts`): bounded, in-memory workers, window
//! inventories and requests, one broker per pacer home. Every call prunes first, so nothing waits
//! on a timer, and a restart drops it all.
#![allow(clippy::result_large_err)]
use crate::{
    metadata::{Metadata, js_number},
    png::validate_png,
};
use pacer_foundation::api::{Code, CoreError};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub const CAPTURE_MAX_BYTES: usize = 16 * 1024 * 1024;
const WORKER_LEASE_MS: i64 = 60_000;
const REQUEST_LIFE_MS: i64 = 60_000;
const RESULT_KEEP_MS: i64 = 30_000;
const UPLOAD_WINDOW_MS: i64 = 10_000;
const CLOCK_SKEW_MS: f64 = 5_000.0;
const WORKERS_MAX: usize = 64;
const REQUESTS_MAX: usize = 16;

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Pending,
    Claimed,
    Uploading,
    Complete,
    Failed,
}

impl Status {
    fn text(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Uploading => "uploading",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }

    fn open(self) -> bool {
        matches!(self, Self::Pending | Self::Claimed | Self::Uploading)
    }
}

/// One owned native window a worker reports.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub label: String,
    pub window_id: String,
    pub pid: f64,
}

struct Worker {
    client_id: String,
    token: String,
    expires_at: i64,
    windows: Vec<Window>,
}

struct Request {
    request_id: String,
    client_id: String,
    window: String,
    mode: String,
    expires_at: i64,
    created_at_ms: i64,
    window_id: Option<String>,
    status: Status,
    image: Option<Vec<u8>>,
    metadata: Option<Value>,
    error: Option<String>,
    upload_nonce: Option<String>,
}

struct Broker {
    key: hmac::Key,
    /// In registration order, as a JavaScript `Map` iterates.
    workers: Vec<Worker>,
    requests: Vec<Request>,
}

static BROKERS: Mutex<Option<HashMap<PathBuf, Broker>>> = Mutex::new(None);

fn random_bytes<const N: usize>() -> Result<[u8; N], CoreError> {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CoreError::new(Code::Internal, "no OS random source"))?;
    Ok(bytes)
}

fn uuid() -> Result<String, CoreError> {
    let mut bytes = random_bytes::<16>()?;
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

fn new_broker() -> Result<Broker, CoreError> {
    Ok(Broker {
        key: hmac::Key::new(hmac::HMAC_SHA256, &random_bytes::<32>()?),
        workers: Vec::new(),
        requests: Vec::new(),
    })
}

/// Runs `f` on the broker of `home` at `now_ms`, after pruning.
pub fn with_broker<T>(
    home: &Path,
    now_ms: i64,
    f: impl FnOnce(&mut Handle<'_>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let mut guard = BROKERS.lock().unwrap_or_else(PoisonError::into_inner);
    let map = guard.get_or_insert_with(HashMap::new);
    if !map.contains_key(home) {
        map.insert(home.to_path_buf(), new_broker()?);
    }
    let Some(broker) = map.get_mut(home) else {
        return Err(CoreError::new(Code::Internal, "capture broker is missing"));
    };
    let mut handle = Handle {
        broker,
        now: now_ms,
    };
    handle.prune();
    f(&mut handle)
}

/// `resetCaptureBroker`: forgets the broker of `home`, as a service start does.
pub fn reset(home: &Path) {
    let mut guard = BROKERS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(map) = guard.as_mut() {
        map.remove(home);
    }
}

/// An upload reservation: the nonce that proves the holder and the instant it must end by.
#[derive(Debug)]
pub struct Upload {
    pub nonce: String,
    pub deadline_ms: i64,
}

pub struct Handle<'a> {
    broker: &'a mut Broker,
    now: i64,
}

/// Compares without stopping at the first difference; a length mismatch is a mismatch.
fn same(given: &str, stored: &str) -> bool {
    let (a, b) = (given.as_bytes(), stored.as_bytes());
    let mut diff = u8::from(a.len() != b.len());
    for (index, byte) in b.iter().enumerate() {
        diff |= a.get(index).copied().unwrap_or(0) ^ byte;
    }
    std::hint::black_box(diff) == 0
}

/// `/^[0-9a-f]{64}$/`.
fn credential(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn expired() -> CoreError {
    CoreError::new(Code::NotFound, "Desktop capture expired or does not exist")
}

fn too_many() -> CoreError {
    CoreError::new(Code::Conflict, "Too many desktop capture workers")
}

impl Handle<'_> {
    fn prune(&mut self) {
        let now = self.now;
        self.broker.requests.retain(|r| r.expires_at >= now);
        self.broker.workers.retain(|w| w.expires_at >= now);
    }

    fn proof(&self, client_id: &str, nonce: &str) -> String {
        let message = json!([client_id, nonce]).to_string();
        let tag = hmac::sign(&self.broker.key, message.as_bytes());
        hex::encode(tag.as_ref())[..32].to_owned()
    }

    fn worker_index(&self, client_id: &str) -> Option<usize> {
        self.broker
            .workers
            .iter()
            .position(|w| w.client_id == client_id)
    }

    fn put_worker(&mut self, client_id: &str, token: String) {
        let expires_at = self.now + WORKER_LEASE_MS;
        match self.worker_index(client_id) {
            Some(index) => {
                let worker = &mut self.broker.workers[index];
                worker.token = token;
                worker.expires_at = expires_at;
            }
            None => self.broker.workers.push(Worker {
                client_id: client_id.to_owned(),
                token,
                expires_at,
                windows: Vec::new(),
            }),
        }
    }

    /// Enrols (or re-enrols) `client_id` and returns its worker credential.
    pub fn register(&mut self, client_id: &str) -> Result<String, CoreError> {
        if self.broker.workers.len() >= WORKERS_MAX && self.worker_index(client_id).is_none() {
            return Err(too_many());
        }
        let nonce = hex::encode(random_bytes::<16>()?);
        let token = format!("{nonce}{}", self.proof(client_id, &nonce));
        self.put_worker(client_id, token.clone());
        Ok(token)
    }

    /// Renews the credential issued by this broker for `client_id`; a credential from another
    /// service run, another client or a replaced registration is refused.
    pub fn renew(&mut self, client_id: &str, token: &str) -> Result<String, CoreError> {
        let rejected =
            || CoreError::new(Code::NotAllowed, "Desktop instance renewal proof rejected");
        if !credential(token) || !same(&token[32..], &self.proof(client_id, &token[..32])) {
            return Err(rejected());
        }
        if self.broker.workers.len() >= WORKERS_MAX && self.worker_index(client_id).is_none() {
            return Err(too_many());
        }
        if let Some(index) = self.worker_index(client_id)
            && self.broker.workers[index].token != token
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Desktop instance credential was replaced",
            ));
        }
        self.put_worker(client_id, token.to_owned());
        Ok(token.to_owned())
    }

    fn authorize(&mut self, client_id: &str, token: &str) -> Result<(), CoreError> {
        let rejected = || {
            CoreError::new(
                Code::NotAllowed,
                "Desktop capture worker credential rejected",
            )
        };
        let now = self.now;
        let worker = self
            .broker
            .workers
            .iter_mut()
            .find(|w| w.client_id == client_id)
            .ok_or_else(rejected)?;
        if !credential(token) || !same(token, &worker.token) {
            return Err(rejected());
        }
        worker.expires_at = now + WORKER_LEASE_MS;
        Ok(())
    }

    fn view(request: &Request) -> Value {
        let mut out = Map::new();
        out.insert("created_at_ms".into(), json!(request.created_at_ms));
        if let Some(id) = &request.window_id {
            out.insert("window_id".into(), json!(id));
        }
        out.insert("request_id".into(), json!(request.request_id));
        out.insert("client_id".into(), json!(request.client_id));
        out.insert("window".into(), json!(request.window));
        out.insert("mode".into(), json!(request.mode));
        out.insert("expires_at".into(), json!(request.expires_at));
        out.insert("status".into(), json!(request.status.text()));
        if let Some(metadata) = &request.metadata {
            out.insert("metadata".into(), metadata.clone());
        }
        if let Some(error) = &request.error {
            out.insert("error".into(), json!(error));
        }
        Value::Object(out)
    }

    /// Asks `client_id`'s worker for a capture of its `window`.
    pub fn request(
        &mut self,
        client_id: &str,
        window: &str,
        mode: &str,
        window_id: Option<&str>,
    ) -> Result<Value, CoreError> {
        let invalid = |message: &str| CoreError::new(Code::InvalidInput, message);
        if window != "main" && window != "tray" {
            return Err(invalid("Only owned main and tray windows can be captured"));
        }
        if mode != "window" && mode != "content" {
            return Err(invalid("Unknown capture mode"));
        }
        if self.worker_index(client_id).is_none() {
            return Err(CoreError::new(
                Code::NotFound,
                "Desktop capture worker is unavailable",
            ));
        }
        let busy = self.broker.requests.len() >= REQUESTS_MAX
            || self
                .broker
                .requests
                .iter()
                .any(|r| r.client_id == client_id && r.status.open());
        if busy {
            return Err(CoreError::new(Code::Conflict, "Desktop capture is busy"));
        }
        if window_id.is_some_and(|id| {
            !(1..=20).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Err(invalid("Invalid native window identity"));
        }
        let request = Request {
            request_id: uuid()?,
            client_id: client_id.to_owned(),
            window: window.to_owned(),
            mode: mode.to_owned(),
            expires_at: self.now + REQUEST_LIFE_MS,
            created_at_ms: self.now,
            window_id: window_id.map(str::to_owned),
            status: Status::Pending,
            image: None,
            metadata: None,
            error: None,
            upload_nonce: None,
        };
        let reply = Self::view(&request);
        self.broker.requests.push(request);
        Ok(reply)
    }

    /// The owned windows every connected worker reports.
    pub fn targets(&self) -> Value {
        Value::Array(
            self.broker
                .workers
                .iter()
                .flat_map(|worker| {
                    worker.windows.iter().map(|w| {
                        json!({
                            "label": w.label,
                            "window_id": w.window_id,
                            "pid": js_number(w.pid),
                            "client_id": worker.client_id,
                        })
                    })
                })
                .collect(),
        )
    }

    /// The worker takes its next pending request (`null` when there is none), reporting its windows.
    pub fn claim(
        &mut self,
        client_id: &str,
        token: &str,
        windows: Option<Vec<Window>>,
    ) -> Result<Value, CoreError> {
        self.authorize(client_id, token)?;
        if let Some(windows) = windows
            && let Some(index) = self.worker_index(client_id)
        {
            self.broker.workers[index].windows = windows;
        }
        let next = self
            .broker
            .requests
            .iter_mut()
            .find(|r| r.client_id == client_id && r.status == Status::Pending);
        let Some(request) = next else {
            return Ok(Value::Null);
        };
        request.status = Status::Claimed;
        Ok(Self::view(request))
    }

    fn request_mut(&mut self, id: &str) -> Result<&mut Request, CoreError> {
        self.broker
            .requests
            .iter_mut()
            .find(|r| r.request_id == id)
            .ok_or_else(expired)
    }

    fn owner(&self, id: &str) -> Result<String, CoreError> {
        self.broker
            .requests
            .iter()
            .find(|r| r.request_id == id)
            .map(|r| r.client_id.clone())
            .ok_or_else(expired)
    }

    /// Reserves the one upload of a claimed request before its body is read.
    pub fn begin_upload(&mut self, id: &str, token: &str) -> Result<Upload, CoreError> {
        let owner = self.owner(id)?;
        self.authorize(&owner, token)?;
        let nonce = uuid()?;
        let now = self.now;
        let request = self.request_mut(id)?;
        if request.status != Status::Claimed {
            return Err(CoreError::new(
                Code::Conflict,
                "Capture upload is not available",
            ));
        }
        request.status = Status::Uploading;
        request.upload_nonce = Some(nonce.clone());
        Ok(Upload {
            nonce,
            deadline_ms: request.expires_at.min(now + UPLOAD_WINDOW_MS),
        })
    }

    /// Gives an upload that did not finish back to the claimed state; a no-op for any other holder.
    pub fn release_upload(&mut self, id: &str, nonce: &str) {
        if let Some(request) = self.broker.requests.iter_mut().find(|r| r.request_id == id)
            && request.status == Status::Uploading
            && request.upload_nonce.as_deref() == Some(nonce)
        {
            request.status = Status::Claimed;
            request.upload_nonce = None;
        }
    }

    /// Authorization, state and size checks that come before the image is read; the route runs
    /// them under the lock, validates the PNG outside it and then calls `complete_validated`.
    pub fn precheck(
        &mut self,
        id: &str,
        token: &str,
        len: usize,
        upload_nonce: Option<&str>,
    ) -> Result<String, CoreError> {
        let owner = self.owner(id)?;
        self.authorize(&owner, token)?;
        let (status, nonce) = {
            let request = self.request_mut(id)?;
            (request.status, request.upload_nonce.clone())
        };
        let uploading_here =
            status == Status::Uploading && nonce.is_some() && nonce.as_deref() == upload_nonce;
        if status != Status::Claimed && !uploading_here {
            return Err(CoreError::new(
                Code::Conflict,
                "Capture is not awaiting completion",
            ));
        }
        if len > CAPTURE_MAX_BYTES {
            return Err(CoreError::new(
                Code::TooLarge,
                "Desktop image exceeds 16 MiB",
            ));
        }
        Ok(owner)
    }

    /// Stores an image and its metadata as the request's result, validating the PNG here.
    pub fn complete(
        &mut self,
        id: &str,
        token: &str,
        bytes: &[u8],
        metadata: &Value,
        upload_nonce: Option<&str>,
    ) -> Result<Value, CoreError> {
        self.precheck(id, token, bytes.len(), upload_nonce)?;
        let dims = validate_png(bytes)?;
        self.complete_validated(id, token, bytes, dims, metadata, upload_nonce)
    }

    /// `complete` for a PNG already validated (`dims`) outside the lock; every other check runs again.
    pub fn complete_validated(
        &mut self,
        id: &str,
        token: &str,
        bytes: &[u8],
        dims: (u32, u32),
        metadata: &Value,
        upload_nonce: Option<&str>,
    ) -> Result<Value, CoreError> {
        let owner = self.precheck(id, token, bytes.len(), upload_nonce)?;
        let now = self.now;
        let (width, height) = dims;
        let parsed = Metadata::parse(metadata).ok_or_else(|| {
            CoreError::new(
                Code::InvalidInput,
                "Capture metadata is incomplete or invalid",
            )
        })?;
        let advertised = self.worker_index(&owner).and_then(|index| {
            let wanted = self.broker.requests.iter().find(|r| r.request_id == id)?;
            self.broker.workers[index]
                .windows
                .iter()
                .find(|w| w.label == wanted.window)
                .cloned()
        });
        let request = self.request_mut(id)?;
        if request
            .window_id
            .as_ref()
            .is_some_and(|wanted| *wanted != parsed.window_id)
        {
            return Err(CoreError::new(
                Code::Conflict,
                "Native window was replaced before capture",
            ));
        }
        if advertised.is_some_and(|w| w.window_id != parsed.window_id || w.pid != parsed.pid) {
            return Err(CoreError::new(
                Code::Conflict,
                "Capture does not match its owned native window",
            ));
        }
        if parsed.captured_at_ms < request.created_at_ms as f64
            || parsed.captured_at_ms > now as f64 + CLOCK_SKEW_MS
            || parsed.width.is_some_and(|w| w != f64::from(width))
            || parsed.height.is_some_and(|h| h != f64::from(height))
        {
            return Err(CoreError::new(
                Code::InvalidInput,
                "Capture metadata does not describe the returned image",
            ));
        }
        if parsed.method != request.mode
            || !parsed.scale.is_finite()
            || parsed.scale <= 0.0
            || parsed.scale > 8.0
        {
            return Err(CoreError::new(
                Code::InvalidInput,
                "Capture metadata or geometry is invalid",
            ));
        }
        request.status = Status::Complete;
        request.image = Some(bytes.to_vec());
        request.metadata = Some(parsed.with_size(width, height));
        request.expires_at = now + RESULT_KEEP_MS;
        Ok(Self::view(request))
    }

    /// The worker reports that it could not capture.
    pub fn fail(&mut self, id: &str, token: &str, message: &str) -> Result<Value, CoreError> {
        let owner = self.owner(id)?;
        self.authorize(&owner, token)?;
        let now = self.now;
        let request = self.request_mut(id)?;
        if request.status != Status::Claimed {
            return Err(CoreError::new(
                Code::Conflict,
                "Capture is not awaiting completion",
            ));
        }
        request.status = Status::Failed;
        request.error = Some(message.chars().take(256).collect());
        request.expires_at = now + RESULT_KEEP_MS;
        Ok(Self::view(request))
    }

    pub fn result(&mut self, id: &str) -> Result<Value, CoreError> {
        self.request_mut(id).map(|r| Self::view(r))
    }

    /// The PNG of a completed capture.
    pub fn image(&mut self, id: &str) -> Result<Vec<u8>, CoreError> {
        let request = self.request_mut(id)?;
        match (&request.status, &request.image) {
            (Status::Complete, Some(image)) => Ok(image.clone()),
            _ => Err(CoreError::new(Code::Conflict, "Capture image is not ready")),
        }
    }
}

#[cfg(test)]
#[path = "broker/tests.rs"]
mod tests;
