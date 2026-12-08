//! Sealed `_host.plugin.call` for Core plugin calls under the native owner.
//!
//! Core sends the same `spawn_spec` and `call_authority` bodies the serve
//! plugin service fetches over `/_internal/plugins`, plus the scope roots
//! (`$HOME`, `$PACER_HOME`, `$ACCOUNT_HOME`) of the call. The owner starts the
//! child when absent, answers `plugin.hello` once, and binds a call-scoped
//! capability session, so Core never spawns a second owner for the plugin id.

use crate::{
    CoreForward, PluginCapabilitySession, ProcessContext,
    bridge_listener::SharedOwner,
    call_resources_from_value, core_capability,
    crash::{CrashBook, StartFailure, crash_message, start_lane},
    executor_context_from_value, host_snapshots_from_value, observation_bootstrap_from_value,
    orca_context_from_value,
    owner::{OwnerError, PluginLane},
    session_for_call_in, worktree_context_from_value,
};
use pacer_plugin_host::{ProcessError, ScopeRoots, SpawnSpec};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};

/// The registry's `HELLO_DEADLINE_MS`; the call's own deadline still bounds it.
const HELLO_DEADLINE: Duration = Duration::from_secs(10);
const DEFAULT_TTL_MS: u64 = 30_000;
/// How long a restart waits for the stopped child's lane to settle.
const RESTART_SETTLE: Duration = Duration::from_secs(5);
/// TypeScript `appendPluginLog` keeps this many UTF-16 code units of a line.
const LOG_MAX_UNITS: usize = 4096;
/// Orca and hosts capability handlers lock the owner, which waits for this call's lane.
const REENTRANT_RESOURCES: &str =
    "orca and hosts resources re-enter the process owner and are not served over the bridge";
/// Refusal text when the pinned child is gone or replaced.
pub(crate) const EXPECTED_CHILD_CHANGED: &str = "host runner provider changed";

/// A failed sealed call with the `CoreError` code Core should raise.
#[derive(Debug)]
pub struct CallFailure {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    /// The child's own JSON-RPC error reply, relayed; never an owner or Core failure.
    pub from_plugin: bool,
}

fn failure(code: &str, error: impl Display) -> CallFailure {
    CallFailure {
        code: code.to_owned(),
        message: error.to_string(),
        hint: None,
        from_plugin: false,
    }
}

fn refused(error: impl Display) -> CallFailure {
    failure("plugin_refused", error)
}

fn unavailable(error: impl Display) -> CallFailure {
    failure("plugin_unavailable", error)
}

fn expired() -> CallFailure {
    failure("plugin_timeout", "plugin call passed its absolute deadline")
}

fn cancelled() -> CallFailure {
    failure("plugin_timeout", "plugin call was cancelled")
}

/// A hello that outlived its own cap, as the registry's request timer words it.
/// When the call's deadline ends the wait first, the call has expired instead.
fn hello_failure(error: OwnerError, wait: Duration) -> CallFailure {
    match &error {
        OwnerError::Process(text)
            if wait == HELLO_DEADLINE && *text == ProcessError::Timeout.to_string() =>
        {
            failure(
                "plugin_timeout",
                format!("plugin.hello passed its {} ms deadline", wait.as_millis()),
            )
        }
        _ => call_failure(error, "plugin_refused"),
    }
}

/// Keep timeouts and the child's own `{message, data:{code, hint}}` error.
fn call_failure(error: OwnerError, fallback: &str) -> CallFailure {
    if let OwnerError::Process(text) = &error {
        if *text == ProcessError::Timeout.to_string() {
            return expired();
        }
        if *text == ProcessError::Cancelled.to_string() {
            return cancelled();
        }
        let owner_prefix = ProcessError::OwnerRefused(String::new()).to_string();
        if let Some(Ok(reply)) = text
            .strip_prefix(&owner_prefix)
            .map(serde_json::from_str::<Value>)
        {
            return CallFailure {
                code: reply["data"]["code"]
                    .as_str()
                    .unwrap_or(fallback)
                    .to_owned(),
                message: reply["message"]
                    .as_str()
                    .unwrap_or("plugin call refused")
                    .to_owned(),
                hint: reply["data"]["hint"].as_str().map(str::to_owned),
                from_plugin: false,
            };
        }
        let prefix = ProcessError::Unavailable(String::new()).to_string();
        if let Some(Ok(reply)) = text
            .strip_prefix(&prefix)
            .map(serde_json::from_str::<Value>)
            && reply.is_object()
        {
            return CallFailure {
                code: reply["data"]["code"]
                    .as_str()
                    .unwrap_or(fallback)
                    .to_owned(),
                message: reply["message"]
                    .as_str()
                    .unwrap_or("plugin error")
                    .to_owned(),
                hint: reply["data"]["hint"].as_str().map(str::to_owned),
                from_plugin: true,
            };
        }
    }
    failure(fallback, error)
}

fn remaining(until: Instant) -> Result<Duration, CallFailure> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(expired())
    } else {
        Ok(left)
    }
}

/// Wait for a lock within the call's absolute deadline and cancellation.
async fn within<T>(
    until: Instant,
    cancel: &watch::Receiver<bool>,
    lock: impl Future<Output = T>,
) -> Result<T, CallFailure> {
    let mut cancel = cancel.clone();
    if *cancel.borrow() {
        return Err(cancelled());
    }
    tokio::select! {
        guard = tokio::time::timeout_at(until.into(), lock) => guard.map_err(|_| expired()),
        Ok(()) = cancel.changed() => Err(cancelled()),
    }
}

/// Unique per call; the child echoes it on the call's capability requests.
fn call_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("native-call-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Core-sealed spawn, hello, authority and scope roots for one call.
pub(crate) struct SealedCall {
    spec: SpawnSpec,
    hello: Value,
    authority: Value,
    roots: ScopeRoots,
    environment: HashMap<String, String>,
    core_methods: HashSet<String>,
    /// Features the child must have negotiated before Core lets the method run.
    required: Vec<String>,
    /// Core's restart backoff: the child may not start before this epoch ms.
    next_start_at: Option<u64>,
    /// Core's pin for one host-issued SSH sequence: the call runs only on the tracked child with
    /// this pid. The owner never starts, restarts or substitutes a child for such a call.
    expect_pid: Option<u32>,
}

impl SealedCall {
    /// `Ok(None)` keeps the bare call contract (call an already tracked child).
    pub(crate) fn from_params(params: &Value) -> Result<Option<Self>, &'static str> {
        let Some(spawn) = params.get("spawn") else {
            return Ok(None);
        };
        let argv = spawn
            .get("argv")
            .and_then(Value::as_array)
            .ok_or("missing spawn argv")?
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .filter(|argv| !argv.is_empty())
            .ok_or("invalid spawn argv")?;
        let cwd = spawn
            .get("cwd")
            .and_then(Value::as_str)
            .ok_or("missing spawn cwd")?;
        let mut env = HashMap::new();
        if let Some(object) = spawn.get("env").and_then(Value::as_object) {
            for (key, value) in object {
                let text = value.as_str().ok_or("invalid spawn env")?;
                env.insert(key.clone(), text.to_owned());
            }
        }
        let hello = spawn
            .get("hello")
            .filter(|hello| hello.is_object())
            .cloned()
            .ok_or("missing spawn hello")?;
        let next_start_at = match spawn.get("nextStartAt") {
            None | Some(Value::Null) => None,
            Some(at) => Some(at.as_u64().ok_or("invalid spawn nextStartAt")?),
        };
        let authority = params
            .get("authority")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !authority.is_object() {
            return Err("invalid authority");
        }
        let root = |name: &str| -> Result<Option<String>, &'static str> {
            match params.get("scopeRoots").and_then(|roots| roots.get(name)) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(path)) => Ok(Some(path.clone())),
                Some(_) => Err("invalid scopeRoots"),
            }
        };
        let roots = ScopeRoots {
            home: root("home")?,
            pacer_home: root("pacerHome")?,
            account_home: root("accountHome")?,
        };
        let mut environment = HashMap::new();
        match params.get("processEnv") {
            None | Some(Value::Null) => {}
            Some(Value::Object(object)) => {
                for (key, value) in object {
                    let text = value.as_str().ok_or("invalid processEnv")?;
                    environment.insert(key.clone(), text.to_owned());
                }
            }
            Some(_) => return Err("invalid processEnv"),
        }
        let mut core_methods = HashSet::new();
        match params.get("coreMethods") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let method = item
                        .as_str()
                        .filter(|method| core_capability(method).is_some())
                        .ok_or("invalid coreMethods")?;
                    core_methods.insert(method.to_owned());
                }
            }
            Some(_) => return Err("invalid coreMethods"),
        }
        let mut required = Vec::new();
        match params.get("requireFeatures") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let feature = item
                        .as_str()
                        .filter(|feature| feature_minimum(feature).is_some())
                        .ok_or("invalid requireFeatures")?;
                    required.push(feature.to_owned());
                }
            }
            Some(_) => return Err("invalid requireFeatures"),
        }
        let expect_pid = match params.get("expectPid") {
            None | Some(Value::Null) => None,
            Some(pid) => Some(
                pid.as_u64()
                    .and_then(|pid| u32::try_from(pid).ok())
                    .filter(|pid| *pid > 0)
                    .ok_or("invalid expectPid")?,
            ),
        };
        Ok(Some(Self {
            spec: SpawnSpec {
                argv,
                cwd: cwd.into(),
                env,
            },
            hello,
            authority,
            roots,
            environment,
            core_methods,
            required,
            next_start_at,
            expect_pid,
        }))
    }
}

/// How a sealed call found its child ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelloSource {
    /// This call sent `plugin.hello`.
    Ran,
    /// A concurrent call sent it while this one waited for the hello turn.
    Waited,
    /// The child was ready before this call reached it.
    Known,
}

/// What a sealed call produced, whether or not the method succeeded.
struct Sealed {
    value: Result<Value, CallFailure>,
    /// The ready summary (`Value::Null` when readied without one), once known.
    hello: Option<(Value, HelloSource)>,
    /// The call's `capability.log` lines: `(level, message)`.
    logs: Vec<(String, String)>,
    /// The serving child's pid (`None` when unknown or the call never reached a lane).
    pid: Option<u32>,
}

impl Sealed {
    fn failed(failure: CallFailure) -> Self {
        Self {
            value: Err(failure),
            hello: None,
            logs: Vec::new(),
            pid: None,
        }
    }
}

/// A `capability.log` message cut to the plugin log's line limit on a character boundary.
pub(crate) fn log_line(mut message: String) -> String {
    let mut units = 0;
    let cut = message.char_indices().find_map(|(at, ch)| {
        units += ch.len_utf16();
        (units > LOG_MAX_UNITS).then_some(at)
    });
    if let Some(cut) = cut {
        message.truncate(cut);
    }
    message
}

/// Start (when absent), hello (once) and call a plugin under the shared owner.
///
/// Returns `{value, hello, logs, pid}`: `hello` carries the `{protocol, served}`
/// recorded when this child answered `plugin.hello`, so Core can restore
/// readiness even when it gave up on the call that ran the hello; each log is
/// `{level, message}`; `pid` is the serving child's pid (`null` when unknown).
/// A failed call returns its logs, the hello (when this
/// child answered it) and the serving child's pid with the failure, since flag-off writes each line as it
/// arrives and still learns the hello a failed call carried back. `until` is the
/// caller's absolute deadline and covers the owner and lane waits and the hello.
/// The owner lock is held only to start the child and find its lane. `core`
/// carries the Core-sealed `coreMethods` back to the calling Core.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_sealed(
    owner: &SharedOwner,
    id: &str,
    method: &str,
    params: Value,
    until: Instant,
    cancel: &watch::Receiver<bool>,
    sealed: SealedCall,
    core: Option<CoreForward>,
) -> Result<Value, Box<(CallFailure, Value, Vec<Value>, Option<u32>)>> {
    let outcome = run_sealed(owner, id, method, params, until, cancel, sealed, core).await;
    let logs = outcome
        .logs
        .into_iter()
        .map(|(level, message)| json!({"level": level, "message": log_line(message)}))
        .collect::<Vec<_>>();
    let hello = outcome.hello.map_or(Value::Null, |(hello, _)| hello);
    let pid = outcome.pid;
    let value = match outcome.value {
        Ok(value) => value,
        Err(failure) => return Err(Box::new((failure, hello, logs, pid))),
    };
    Ok(json!({"value": value, "hello": hello, "logs": logs, "pid": pid}))
}

#[allow(clippy::too_many_arguments)]
async fn run_sealed(
    owner: &SharedOwner,
    id: &str,
    method: &str,
    params: Value,
    until: Instant,
    cancel: &watch::Receiver<bool>,
    sealed: SealedCall,
    core: Option<CoreForward>,
) -> Sealed {
    match prepare_sealed(owner, id, method, until, cancel, sealed, core).await {
        Ok(prepared) => prepared.run(id, method, params, until, cancel).await,
        Err(failure) => Sealed::failed(failure),
    }
}

/// A started lane and the call-scoped session built for one sealed call.
struct Prepared {
    lane: Arc<PluginLane>,
    session: Arc<Mutex<PluginCapabilitySession>>,
    hello: Value,
    reentrant: bool,
    /// `_meta.capabilityCall` for the method: the sealed observation token, else
    /// a fresh token for a reentrant plugin's overlapping calls.
    token: Option<String>,
    required: Vec<String>,
    core_methods: HashSet<String>,
    core_forward: Option<CoreForward>,
    /// The owner's crash book, so a hello that missed its deadline can still be
    /// recorded as a crash (the monitor would otherwise skip a live child).
    crash_book: Arc<CrashBook>,
}

async fn prepare_sealed(
    owner: &SharedOwner,
    id: &str,
    method: &str,
    until: Instant,
    cancel: &watch::Receiver<bool>,
    sealed: SealedCall,
    core: Option<CoreForward>,
) -> Result<Prepared, CallFailure> {
    let authority = &sealed.authority;
    let resources = call_resources_from_value(authority.get("resources").unwrap_or(&json!({})))
        .map_err(refused)?;
    let grants = authority
        .get("grants")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let ttl = authority
        .get("ttlMs")
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_TTL_MS);
    let observation = observation_bootstrap_from_value(authority).map_err(refused)?;
    let host_attach = host_snapshots_from_value(authority).map_err(refused)?;
    let orca_context = orca_context_from_value(authority).map_err(refused)?;
    let worktree_context = worktree_context_from_value(authority).map_err(refused)?;
    let executor_context = executor_context_from_value(authority).map_err(refused)?;
    // Core holds the Orca attempt session and live grant, so it must answer their effects.
    let core_orca = sealed
        .core_methods
        .iter()
        .any(|method| core_capability(method) == Some("orca"));
    if ((resources.orca_attempt.is_some() || resources.orca_live.is_some()) && !core_orca)
        || !resources.hosts.is_empty()
        || !host_attach.is_empty()
    {
        return Err(unavailable(REENTRANT_RESOURCES));
    }

    // A pinned call never starts, restarts or substitutes a child: it runs only
    // on the tracked ready lane whose pid Core sealed as `expectPid`.
    let lane = match sealed.expect_pid {
        Some(pid) => {
            let guard = within(until, cancel, owner.lock()).await?;
            let (lane, _) = guard
                .lane_for_call(id)
                .map_err(|_| unavailable(EXPECTED_CHILD_CHANGED))?;
            if lane.process().is_alive() && lane.process().pid() == Some(pid) && lane.is_ready() {
                lane
            } else {
                return Err(unavailable(EXPECTED_CHILD_CHANGED));
            }
        }
        None => {
            let start = || async {
                start_lane(
                    owner,
                    id,
                    &sealed.spec,
                    sealed.next_start_at,
                    until,
                    Some(cancel),
                )
                .await
                .map_err(|error| match error {
                    StartFailure::Owner(OwnerError::Closing) => CallFailure {
                        hint: Some("Restart the pacer service.".into()),
                        ..unavailable(OwnerError::Closing)
                    },
                    StartFailure::Owner(error @ OwnerError::Failing(_)) => CallFailure {
                        hint: Some("Enable the plugin through the pacer service.".into()),
                        ..unavailable(error)
                    },
                    StartFailure::Owner(error) => unavailable(error),
                    StartFailure::Crashed(text) => unavailable(format!("{method}: {text}")),
                    StartFailure::Deadline => expired(),
                    StartFailure::BeforeStartup => failure("plugin_timeout", error),
                    StartFailure::Cancelled => cancelled(),
                })
            };
            let mut lane = start().await?;
            // A child whose generation was sealed under another observation fingerprint
            // runs the old manifest, config or grant: the registry stops it and starts
            // a fresh one before admitting the call.
            let sealed_generation = observation.as_ref().and_then(|o| o.generation.clone());
            if let (Some(sealed), Some(live)) = (sealed_generation, lane.observation().generation())
                && sealed != live
            {
                lane.observation().retire();
                let _ = lane.process().terminate().await;
                lane.wait_settled(RESTART_SETTLE).await;
                lane = start().await?;
            }
            lane
        }
    };
    let process = ProcessContext {
        account_home: sealed.roots.account_home.clone(),
        environment: sealed.environment,
    };
    let reentrant = sealed.hello["manifest"]["reentrant"] == true;
    let token = observation
        .as_ref()
        .map(|bootstrap| bootstrap.call_token.clone())
        .or_else(|| reentrant.then(call_token));
    let mut session = session_for_call_in(
        &sealed.hello,
        resources,
        grants,
        Duration::from_millis(ttl),
        observation,
        Some(&host_attach),
        orca_context,
        worktree_context,
        executor_context,
        &process,
    )
    .map_err(refused)?;
    session.seal_call_authority(authority);
    session.broker_mut().set_scope_roots(sealed.roots);
    session.bind_observation_lane(lane.observation().clone());
    // Give the session the Core-sealed method set before the hello so a child
    // that asks for one while answering `plugin.hello` is refused locally
    // (`capability_denied`) instead of reaching the native broker (R1), and
    // `$/resultChunk` transport requests are relayed once Core is bound.
    session.bind_core_methods(sealed.core_methods.clone());
    // Core forwarding binds only after the hello and the `requireFeatures` gate
    // pass (below): a child must not reach Core-run methods while it answers
    // `plugin.hello`, before Core knows whether it negotiated the feature.
    let core_forward = core.filter(|_| !sealed.core_methods.is_empty());
    session
        .bind_process_owner_hosts(owner.clone())
        .map_err(refused)?;
    if !core_orca {
        session
            .bind_process_owner_orca(owner.clone())
            .map_err(refused)?;
    }
    session
        .bind_process_owner_worktree()
        .await
        .map_err(refused)?;
    session.bind_process_owner_executor().map_err(refused)?;
    Ok(Prepared {
        lane,
        session: Arc::new(Mutex::new(session)),
        hello: sealed.hello,
        reentrant,
        token,
        required: sealed.required,
        core_methods: sealed.core_methods,
        core_forward,
        crash_book: owner.lock().await.crash_book(),
    })
}

/// A call admitted behind a stop must not write to the stopping child.
fn admitted(lane: &PluginLane) -> Result<(), CallFailure> {
    lane.admit().map_err(unavailable)
}

impl Prepared {
    async fn run(
        self,
        id: &str,
        method: &str,
        params: Value,
        until: Instant,
        cancel: &watch::Receiver<bool>,
    ) -> Sealed {
        let pid = self.lane.process().pid();
        let mut hello = None;
        let value = self
            .call(id, method, params, until, cancel, &mut hello)
            .await;
        let logs = self.session.lock().await.take_logs();
        Sealed {
            value,
            hello,
            logs,
            pid,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        until: Instant,
        cancel: &watch::Receiver<bool>,
        ready: &mut Option<(Value, HelloSource)>,
    ) -> Result<Value, CallFailure> {
        let lane = &self.lane;
        let session = &self.session;
        let answer = || {
            let session = session.clone();
            move |capability: String, body: Value, meta: Option<Value>| {
                let session = session.clone();
                async move { session.lock().await.answer(&capability, body, meta).await }
            }
        };
        // A reentrant plugin's calls share the child and each carries its own
        // capability token; any other plugin answers one call at a time.
        let (_shared, _exclusive) = if self.reentrant {
            (Some(within(until, cancel, lane.gate().read()).await?), None)
        } else {
            (
                None,
                Some(within(until, cancel, lane.gate().write()).await?),
            )
        };
        admitted(lane)?;
        let known = |lane: &PluginLane| {
            lane.ready_hello()
                .or_else(|| lane.is_ready().then_some(Value::Null))
        };
        let hello = match known(lane) {
            Some(info) => {
                *ready = Some((info.clone(), HelloSource::Known));
                info
            }
            None => {
                let _hello = within(until, cancel, lane.hello_turn().lock()).await?;
                match known(lane) {
                    Some(info) => {
                        *ready = Some((info.clone(), HelloSource::Waited));
                        info
                    }
                    None => {
                        admitted(lane)?;
                        let wait = remaining(until)?.min(HELLO_DEADLINE);
                        let reply = lane
                            .process()
                            .request_with_handler(
                                "plugin.hello",
                                self.hello.clone(),
                                wait,
                                Some(cancel),
                                answer(),
                            )
                            .await;
                        let reply = match reply {
                            Ok(reply) => reply,
                            Err(error) => {
                                return Err(match crash_message(lane, id, "plugin.hello").await {
                                    Some(message) => {
                                        // A crash failure carries no hello.
                                        *ready = None;
                                        unavailable(message)
                                    }
                                    None => {
                                        self.stop_unanswered(lane, id, wait).await;
                                        hello_failure(error.into(), wait)
                                    }
                                });
                            }
                        };
                        let info = ready_info(&reply, &self.hello);
                        lane.mark_ready(Some(info.clone()));
                        *ready = Some((info.clone(), HelloSource::Ran));
                        info
                    }
                }
            }
        };
        // Requests the child sends between calls go to its own idle session from now on.
        lane.observation().install(id, &self.hello, lane.process());
        // A child readied without a recorded summary has no known features.
        if let Some(feature) = self.required.iter().find(|feature| {
            !hello["features"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == feature.as_str()))
        }) {
            return Err(failure(
                "capability_denied",
                format!("{method} requires the negotiated {feature} feature"),
            ));
        }
        // The gate passed: only now may this call's capability requests reach Core.
        if let Some(core) = self.core_forward.clone() {
            // Pass whether the child negotiated `chunkedResults` so Core only
            // assembles chunks the child was admitted to send.
            let chunked = hello["features"]
                .as_array()
                .is_some_and(|features| features.iter().any(|feature| feature == "chunkedResults"));
            session
                .lock()
                .await
                .bind_core(core, self.core_methods.clone(), chunked);
        }
        admitted(lane)?;
        let metadata = self
            .token
            .as_ref()
            .map(|token| json!({"capabilityCall": token}));
        let value = lane
            .process()
            .request_with_metadata(
                method,
                params,
                metadata,
                remaining(until)?,
                Some(cancel),
                answer(),
            )
            .await;
        match value {
            Ok(value) => Ok(value),
            Err(error) => Err(match crash_message(lane, id, method).await {
                Some(message) => {
                    // The child died after it answered the hello: the crash path
                    // already set Core's state, so the failure must not carry a
                    // hello that would mark the dead child ready again.
                    *ready = None;
                    unavailable(message)
                }
                None => call_failure(error.into(), "plugin_unavailable"),
            }),
        }
    }
}

/// Settles a lane when dropped, so a call abandoned mid-report never leaves
/// [`crate::ProcessOwner::ensure`] waiting on a lane nobody will settle.
struct SettleOnDrop<'a>(&'a PluginLane);

impl Drop for SettleOnDrop<'_> {
    fn drop(&mut self) {
        self.0.settle();
    }
}

impl Prepared {
    /// The child lived on but did not answer the hello within `wait`: mirror
    /// flag-off, whose `start()` catch in `src/plugins/registry.ts` stops the
    /// child and calls `recordCrash` unconditionally (even when a stop raced the
    /// hello), so the owner's book and Core's `restarts` match.
    ///
    /// The exit is claimed before the stop: if the child died on its own in the
    /// instant after `crash_message` saw it alive, the monitor has (or will)
    /// claim it first and records it with its exit reason, otherwise the monitor
    /// sees the claim and leaves the record, report and settle to this call.
    /// Exactly one crash lands either way. As the monitor does, the crash is
    /// recorded and reported before the lane settles, so `ensure` never
    /// replaces the dead lane before its crash is on record.
    async fn stop_unanswered(&self, lane: &PluginLane, id: &str, wait: Duration) {
        if !lane.claim_exit() {
            let _ = lane.process().terminate().await;
            return;
        }
        let _settle = SettleOnDrop(lane);
        self.crash_book.record(id);
        let _ = lane.process().terminate().await;
        let reason = format!("plugin.hello passed its {} ms deadline", wait.as_millis());
        self.crash_book.report(id, &reason).await;
    }
}

/// The protocol minor that introduced each host feature (`registry.ts` hello).
fn feature_minimum(feature: &str) -> Option<u32> {
    match feature {
        "chunkedResults" => Some(1),
        "httpBodyChunks" => Some(2),
        "fileWriteChunks" | "plannerInstallTransactions" => Some(4),
        "policyObservations" => Some(6),
        "policyRedactionMetadata" => Some(8),
        _ => None,
    }
}

/// `{protocol, served, features}` for a child's `plugin.hello` reply to the
/// sealed `hello`: features are those the host offered, the child answered and
/// the child's protocol minor admits, as the flag-off registry negotiates.
pub fn ready_info(reply: &Value, hello: &Value) -> Value {
    let protocol = reply["protocol"].as_str().unwrap_or("");
    let mut served = vec!["diagnostic".to_owned()];
    for point in reply["contributes"].as_array().into_iter().flatten() {
        if let Some(name) = point.as_str()
            && !served.iter().any(|known| known == name)
        {
            served.push(name.to_owned());
        }
    }
    let mut parts = protocol.split('.');
    let minor = (parts.next() == Some("1"))
        .then(|| parts.next().and_then(|part| part.parse::<u32>().ok()))
        .flatten()
        .unwrap_or(0);
    let offered = hello["features"].as_array().cloned().unwrap_or_default();
    let mut features: Vec<&str> = Vec::new();
    for feature in reply["features"].as_array().into_iter().flatten() {
        if let Some(name) = feature.as_str()
            && offered.iter().any(|item| item == name)
            && feature_minimum(name).is_some_and(|minimum| minor >= minimum)
            && !features.contains(&name)
        {
            features.push(name);
        }
    }
    json!({"protocol": protocol, "served": served, "features": features})
}

#[cfg(test)]
mod tests {
    use super::{log_line, ready_info};
    use serde_json::json;

    #[test]
    fn log_lines_keep_4096_utf16_units_on_a_character_boundary() {
        assert_eq!(log_line("a".repeat(5000)), "a".repeat(4096));
        assert_eq!(log_line("é".repeat(4096)), "é".repeat(4096));
        // An astral character is two units; one that would straddle the limit is dropped.
        assert_eq!(
            log_line(format!("{}😀b", "a".repeat(4095))),
            "a".repeat(4095)
        );
        assert_eq!(log_line("😀".repeat(2049)), "😀".repeat(2048));
    }

    #[test]
    fn ready_info_keeps_offered_features_the_protocol_admits() {
        let hello = json!({"features": ["chunkedResults", "plannerInstallTransactions"]});
        let reply = |protocol: &str| {
            json!({"protocol": protocol, "contributes": ["planner", "planner"],
                "features": ["plannerInstallTransactions", "chunkedResults", "chunkedResults", "fileWriteChunks", "madeUp"]})
        };
        assert_eq!(
            ready_info(&reply("1.10.0"), &hello),
            json!({"protocol": "1.10.0", "served": ["diagnostic", "planner"],
                "features": ["plannerInstallTransactions", "chunkedResults"]})
        );
        assert_eq!(
            ready_info(&reply("1.3.0"), &hello)["features"],
            json!(["chunkedResults"])
        );
        assert_eq!(ready_info(&reply("2.4.0"), &hello)["features"], json!([]));
        assert_eq!(
            ready_info(&json!({"protocol": "1.10.0"}), &hello)["features"],
            json!([])
        );
    }
}
