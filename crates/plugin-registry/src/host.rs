//! The registry: the one owner of plugin children inside `pacer serve`.
//!
//! State is derived, not stored: every snapshot rescans the plugin folders and rereads the
//! `plugins:` grants, so an edit made by another door (or by hand) is seen at once. Only
//! what disk cannot say is kept: the live lanes, which plugins are starting, why a plugin
//! last failed, and the crash book (the 60 s window and backoff of the process owner).
//!
//! States: `refused` (manifest or entry rejected), `disabled`, `needs_grant`, `idle`,
//! `starting`, `ready`, `failing` (three crashes in 60 s, or a handshake that was refused,
//! until `plugin.enable`).

use crate::{
    discover::{self, Found, Loaded},
    error::CallError,
    guard,
    observe::Feeds,
    seal::{CallSeal, NoSeal, Sealer},
    seams::{Lifecycle, LifecycleObserver, Observations, Silent},
    session::{Opening, Session},
    staging::{HOST_BUDGET, StagingBudget},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{PluginGrant, PluginsConfig, SpawnSpec};
use pacer_plugin_ops::public::Entry;
use pacer_plugin_protocol::{HelloResult, VERSION};
use pacer_plugin_runtime::{
    OwnerError, PluginLane, ProcessError, ProcessOwner, SharedOwner, append_plugin_log,
    crash::CrashBook, crash_message, ready_info, terminate_lanes,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::time::{Instant, sleep_until, timeout_at};

/// How long a plugin has to answer `plugin.hello`.
pub const HELLO_DEADLINE: Duration = Duration::from_secs(10);
/// The `plugin.hello` features this host serves: chunked results (staged in memory, see
/// [`crate::staging`]), the two brokered transfers, and the two policy features (task reads
/// and events for policy plugins; the redaction metadata a plugin without `tasks.read`
/// gets in place of the goal), and the planner install transaction (A14).
pub const HELLO_FEATURES: [&str; 6] = [
    "chunkedResults",
    "httpBodyChunks",
    "fileWriteChunks",
    "policyObservations",
    "policyRedactionMetadata",
    "plannerInstallTransactions",
];
/// A call with no deadline of its own.
pub const DEFAULT_CALL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub home: PathBuf,
    pub pacer_home: PathBuf,
    /// `PATH` handed to children (the only inherited variable besides the fixed ones).
    pub path: String,
    /// The `pacer` executable that runs `_attempt-exec`, the S1.4 start gate. `None` runs
    /// the entry directly (library tests); the service always sets it.
    pub gate_exe: Option<PathBuf>,
    pub pacer_version: String,
    /// Refuse to start a plugin when there is no `gate_exe` (fail closed). The service sets
    /// it; library tests leave it off and run entries directly.
    pub require_gate: bool,
    /// False when no service owns processes: operations read disk and edit config only.
    pub serving: bool,
    /// Record each child under `run/plugins` and sweep the ones a killed service left behind.
    /// Only the service owns that folder: a CLI process that runs a provider for the life of one
    /// verb leaves it alone, so it never signals or forgets the service's children.
    pub sweep: bool,
}

impl HostConfig {
    pub fn from_ctx(ctx: &Ctx, gate_exe: Option<PathBuf>, serving: bool) -> Self {
        Self {
            home: ctx.home.clone(),
            pacer_home: ctx.pacer_home.clone(),
            path: ctx.env.get("PATH").cloned().unwrap_or_default(),
            gate_exe,
            pacer_version: env!("CARGO_PKG_VERSION").to_owned(),
            require_gate: false,
            serving,
            sweep: true,
        }
    }
}

#[derive(Default)]
struct Live {
    lanes: HashMap<String, Arc<PluginLane>>,
    starting: HashSet<String>,
    /// Why the plugin last stopped answering (crash text), for the refusal that follows.
    last_error: HashMap<String, String>,
    /// A handshake that was refused: reported as `failing` until the plugin is enabled.
    hello_refused: HashMap<String, String>,
}

pub struct Host {
    cfg: HostConfig,
    owner: SharedOwner,
    crashes: Arc<CrashBook>,
    live: Mutex<Live>,
    sealer: Arc<dyn Sealer>,
    observer: Arc<dyn LifecycleObserver>,
    /// Task reads and the event feed for policy plugins (S2.13).
    pub(crate) observations: std::sync::OnceLock<Arc<dyn Observations>>,
    /// The canvas projects this host may grant, when the process has any.
    pub(crate) canvas: std::sync::OnceLock<Arc<dyn crate::tools::CanvasGrants>>,
    pub(crate) feeds: Feeds,
    pub(crate) pumping: std::sync::atomic::AtomicBool,
    pub(crate) me: std::sync::Weak<Host>,
    budget: Arc<StagingBudget>,
    /// The bundled plugins this host runs itself.
    pub(crate) builtins: crate::builtin::Builtins,
}

/// The host of the most recent serving registry in this process (`pacer serve` with no core).
static SERVING: Mutex<std::sync::Weak<Host>> = Mutex::new(std::sync::Weak::new());

/// The serving host of this process, when one runs: the only place plugin children live, so the
/// only one that can run a planner provider. `None` in a door that never owns children.
pub fn serving_host() -> Option<Arc<Host>> {
    SERVING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()
}

/// The runtime the serving host was built on, for callers on a thread of their own (a doctor
/// check) that must wait for one of its tasks.
static RUNTIME: Mutex<Option<tokio::runtime::Handle>> = Mutex::new(None);

/// The runtime of the serving host, when one runs.
pub fn serving_runtime() -> Option<tokio::runtime::Handle> {
    RUNTIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn note_runtime() {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        *RUNTIME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
    }
}

fn core_error(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message.into())
}

impl Host {
    /// A host that owns plugin children (inside `pacer serve`).
    pub fn serving(cfg: HostConfig) -> Arc<Self> {
        Self::with_seams(cfg, Arc::new(NoSeal), Arc::new(Silent))
    }

    /// A host with no processes: list, doctor (without the ping), settings and the config
    /// edits work from disk; a call reports that the service is not running.
    pub fn disk_only(cfg: HostConfig) -> Arc<Self> {
        Self::build(
            HostConfig {
                serving: false,
                ..cfg
            },
            Arc::new(NoSeal),
            Arc::new(Silent),
        )
    }

    fn build(
        cfg: HostConfig,
        sealer: Arc<dyn Sealer>,
        observer: Arc<dyn LifecycleObserver>,
    ) -> Arc<Self> {
        let mut owner = ProcessOwner::native_for_serve();
        owner.set_log_dir(guard::log_dir(&cfg.pacer_home));
        let crashes = owner.crash_book();
        if cfg.serving && cfg.sweep {
            // A child a killed service left behind is killed before anything starts.
            crate::sweep::sweep(&cfg.pacer_home);
        }
        let host = Arc::new_cyclic(|me| Self {
            cfg,
            owner: Arc::new(tokio::sync::Mutex::new(owner)),
            crashes,
            live: Mutex::new(Live::default()),
            sealer,
            observer,
            observations: std::sync::OnceLock::new(),
            canvas: std::sync::OnceLock::new(),
            feeds: Feeds::default(),
            pumping: std::sync::atomic::AtomicBool::new(false),
            me: me.clone(),
            budget: StagingBudget::new(HOST_BUDGET),
            builtins: Default::default(),
        });
        if host.cfg.serving {
            note_runtime();
            *SERVING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&host);
        }
        host
    }

    /// Plug in the sealer of the calls the registry makes itself and S2.13/S2.14's observer.
    /// Call before the first request.
    pub fn with_seams(
        cfg: HostConfig,
        sealer: Arc<dyn Sealer>,
        observer: Arc<dyn LifecycleObserver>,
    ) -> Arc<Self> {
        Self::build(
            HostConfig {
                serving: true,
                ..cfg
            },
            sealer,
            observer,
        )
    }

    pub fn config(&self) -> &HostConfig {
        &self.cfg
    }

    pub(crate) fn budget(&self) -> Arc<StagingBudget> {
        self.budget.clone()
    }

    pub fn is_serving(&self) -> bool {
        self.cfg.serving
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The `plugins:` section: the raw JSON, and the grants that parse.
    pub(crate) fn grants(&self, ctx: &Ctx) -> Result<(Value, PluginsConfig), CoreError> {
        let raw = pacer_plugin_ops::config::read_config(ctx)?;
        let mut config = PluginsConfig {
            disabled: raw["disabled"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            ..PluginsConfig::default()
        };
        if let Some(installed) = raw["installed"].as_object() {
            for (id, grant) in installed {
                // A grant that does not parse covers nothing.
                if let Ok(grant) = serde_json::from_value::<PluginGrant>(grant.clone()) {
                    config.installed.insert(id.clone(), grant);
                }
            }
        }
        Ok((raw, config))
    }

    fn state_of(&self, found: &Found, config: &PluginsConfig) -> (&'static str, Option<String>) {
        let Ok(loaded) = &found.outcome else {
            return ("refused", found.outcome.as_ref().err().cloned());
        };
        let id = found.id.as_str();
        if config.is_disabled(id) {
            return ("disabled", None);
        }
        if !config.grant_covers(&loaded.manifest) {
            return (
                "needs_grant",
                Some(PluginsConfig::needs_text(&loaded.manifest)),
            );
        }
        let live = self.live();
        if self.crashes.is_failing(id) {
            let why = live
                .hello_refused
                .get(id)
                .or_else(|| live.last_error.get(id))
                .cloned();
            return ("failing", why);
        }
        if let Some(lane) = live.lanes.get(id)
            && lane.process().is_alive()
        {
            return (if lane.is_ready() { "ready" } else { "starting" }, None);
        }
        if live.starting.contains(id) {
            return ("starting", None);
        }
        ("idle", None)
    }

    /// The state of plugin `id` (`peek`): `None` when no such folder exists.
    pub fn state(&self, ctx: &Ctx, id: &str) -> Option<&'static str> {
        if pacer_plugin_ops::bundled::is_bundled(id) {
            return pacer_plugin_ops::bundled::state(ctx, id)
                .ok()
                .flatten()
                .map(|s| s.state);
        }
        let found = discover::find(&self.cfg.pacer_home, id)?;
        let (_, config) = self.grants(ctx).ok()?;
        Some(self.state_of(&found, &config).0)
    }

    /// One entry per plugin folder, as the plugin operations read them. A lane that no
    /// longer has a runnable, enabled, granted plugin behind it is asked to stop.
    pub fn snapshot(&self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        let mut found =
            discover::scan(&self.cfg.pacer_home).map_err(|m| core_error(Code::Internal, m))?;
        // A folder named like a bundled plugin never replaces it: it is not listed.
        let present: HashSet<String> = found.iter().map(|f| f.id.clone()).collect();
        found.retain(|f| !self.shadowed(&f.id));
        self.forget_shadows(&present);
        let (raw, config) = self.grants(ctx)?;
        let mut entries = self.bundled_rows(ctx, &raw);
        let mut runnable = HashSet::new();
        for f in &found {
            let (state, error) = self.state_of(f, &config);
            if matches!(state, "idle" | "starting" | "ready" | "failing") {
                runnable.insert(f.id.clone());
            }
            let live = self.live();
            let lane = live.lanes.get(&f.id).filter(|l| l.process().is_alive());
            let hello = lane.and_then(|l| l.ready_hello());
            // An empty contribution (`"policy": {}`) is dropped by the wire type; the
            // declared points are what the person's grant is built from, so they come back.
            let manifest = f.outcome.as_ref().ok().and_then(|l| {
                let mut value = serde_json::to_value(&l.manifest.wire).ok()?;
                for point in &l.manifest.declared_points {
                    if value["contributes"].get(point).is_none() {
                        value["contributes"][point] = json!({});
                    }
                }
                Some(value)
            });
            let value = json!({
                "id": f.id,
                "manifest": manifest,
                "bundled": false,
                "grant": raw["installed"].get(&f.id).cloned().unwrap_or(Value::Null),
                "state": state,
                "error": error,
                "pid": lane.and_then(|l| l.process().pid()),
                "served": hello.as_ref().map_or(json!([]), |h| h["served"].clone()),
                "protocol": hello.as_ref().and_then(|h| h["protocol"].as_str().map(str::to_owned)),
                "restarts": self.crashes.count(&f.id),
            });
            drop(live);
            entries.push(
                serde_json::from_value(value)
                    .map_err(|e| core_error(Code::Internal, e.to_string()))?,
            );
        }
        // Lanes of plugins that were removed, disabled or lost their grant.
        let gone_ids: Vec<String>;
        let stale: Vec<Arc<PluginLane>> = {
            let mut live = self.live();
            let gone: Vec<String> = live
                .lanes
                .keys()
                .filter(|id| !runnable.contains(*id))
                .cloned()
                .collect();
            gone_ids = gone.clone();
            gone.iter().filter_map(|id| live.lanes.remove(id)).collect()
        };
        for lane in stale {
            // An intended stop: SIGTERM, SIGKILL after the grace, and never a crash.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = lane.process().terminate().await;
                });
            } else {
                lane.process().term();
            }
        }
        for id in gone_ids {
            self.forget(&id);
        }
        Ok(entries)
    }

    fn spawn_spec(&self, id: &str, loaded: &Loaded, dir: &std::path::Path) -> SpawnSpec {
        // The whole environment a plugin gets. No PACER_* token, no secret, no inherited
        // variable: secrets reach a plugin only through a broker.
        let env = HashMap::from([
            ("PATH".to_owned(), self.cfg.path.clone()),
            ("HOME".to_owned(), self.cfg.home.display().to_string()),
            (
                "PACER_HOME".to_owned(),
                self.cfg.pacer_home.display().to_string(),
            ),
            ("PACER_PLUGIN_ID".to_owned(), id.to_owned()),
            ("PACER_PLUGIN_PROTOCOL".to_owned(), VERSION.to_owned()),
        ]);
        let entry = loaded.entry.display().to_string();
        let argv = match &self.cfg.gate_exe {
            Some(exe) => vec![
                exe.display().to_string(),
                "_attempt-exec".into(),
                "-".into(),
                dir.display().to_string(),
                entry,
            ],
            None => vec![entry],
        };
        SpawnSpec {
            argv,
            cwd: dir.to_path_buf(),
            env,
        }
    }

    fn note(&self, id: &str, line: &str) {
        let _ = append_plugin_log(&guard::log_dir(&self.cfg.pacer_home), id, "host", line);
    }

    pub(crate) fn remember(&self, id: &str, error: &str) {
        self.live()
            .last_error
            .insert(id.to_owned(), error.to_owned());
        self.note(id, error);
    }

    fn failing_error(&self, id: &str) -> CallError {
        let live = self.live();
        let why = live
            .hello_refused
            .get(id)
            .or_else(|| live.last_error.get(id))
            .cloned()
            .unwrap_or_else(|| "it crashed repeatedly".into());
        CallError::Unavailable(format!(
            "plugin {id} is failing: {why}; run plugin.enable to start it again"
        ))
    }

    /// The runnable plugin `id`: found, valid, enabled and granted. Anything else is the
    /// reason it cannot answer.
    pub(crate) fn runnable(&self, ctx: &Ctx, id: &str) -> Result<(PathBuf, Loaded), CallError> {
        if pacer_plugin_ops::bundled::is_bundled(id) {
            return Err(CallError::Unavailable(format!(
                "plugin {id} is bundled with pacer and runs inside it"
            )));
        }
        if !self.cfg.serving {
            return Err(CallError::Unavailable(format!(
                "plugin {id} is not running: the pacer service is not running, and plugins run only inside it"
            )));
        }
        let found = discover::find(&self.cfg.pacer_home, id)
            .ok_or_else(|| CallError::Unknown(format!("unknown plugin {id}")))?;
        let loaded = found
            .outcome
            .map_err(|reason| CallError::Refused(format!("plugin {id} is refused: {reason}")))?;
        let (_, config) = self
            .grants(ctx)
            .map_err(|e| CallError::Unavailable(e.message))?;
        if config.is_disabled(id) {
            return Err(CallError::Unavailable(format!("plugin {id} is disabled")));
        }
        if !config.grant_covers(&loaded.manifest) {
            return Err(CallError::Unavailable(format!(
                "plugin {id} needs a grant; run plugin.enable"
            )));
        }
        Ok((found.dir, loaded))
    }

    async fn start(
        &self,
        id: &str,
        dir: &std::path::Path,
        loaded: &Loaded,
        until: Instant,
    ) -> Result<Arc<PluginLane>, CallError> {
        if self.cfg.require_gate && self.cfg.gate_exe.is_none() {
            return Err(CallError::Unavailable(format!(
                "plugin {id} was not started: the start gate (pacer _attempt-exec) is unavailable"
            )));
        }
        let spec = self.spawn_spec(id, loaded, dir);
        loop {
            let wait = {
                let mut owner = timeout_at(until, self.owner.lock()).await.map_err(|_| {
                    CallError::Timeout(format!("plugin {id} did not start before its deadline"))
                })?;
                match owner.ensure(id, &spec) {
                    Ok(started) => {
                        let lane = owner.lane(id).ok_or_else(|| {
                            CallError::Unavailable(format!("plugin {id} is not tracked"))
                        })?;
                        if started {
                            // Recorded before the gate opens: a service killed between the
                            // two leaves a record, never an unrecorded child.
                            if self.cfg.sweep {
                                crate::sweep::record(
                                    &self.cfg.pacer_home,
                                    id,
                                    lane.process().pid(),
                                    &loaded.entry,
                                );
                            }
                            if self.cfg.gate_exe.is_some() {
                                lane.process().release_gate().await.map_err(|e| {
                                    CallError::Unavailable(format!("plugin {id}: {e}"))
                                })?;
                            }
                            {
                                let mut live = self.live();
                                live.lanes.insert(id.to_owned(), lane.clone());
                                live.starting.insert(id.to_owned());
                                live.last_error.remove(id);
                            }
                            self.observer.event(
                                id,
                                &Lifecycle::Started {
                                    pid: lane.process().pid(),
                                },
                            );
                        }
                        return Ok(lane);
                    }
                    Err(OwnerError::Backoff { at, .. }) => Instant::from_std(at),
                    Err(OwnerError::Retiring(_)) => Instant::now() + Duration::from_millis(25),
                    Err(OwnerError::Failing(_)) => return Err(self.failing_error(id)),
                    Err(OwnerError::Closing) => {
                        return Err(CallError::Unavailable("pacer is stopping".into()));
                    }
                    Err(error) => {
                        return Err(CallError::Unavailable(format!("plugin {id}: {error}")));
                    }
                }
            };
            if wait > until {
                let why = self.live().last_error.get(id).cloned().unwrap_or_default();
                return Err(CallError::Unavailable(format!(
                    "plugin {id} is restarting after a crash ({why}); try again shortly"
                )));
            }
            sleep_until(wait).await;
        }
    }

    async fn crashed(&self, lane: &PluginLane, id: &str, method: &str) -> Option<CallError> {
        let text = crash_message(lane, id, method).await?;
        self.remember(id, &text);
        self.live().starting.remove(id);
        self.observer.event(
            id,
            &Lifecycle::Crashed {
                reason: text.clone(),
            },
        );
        Some(CallError::Unavailable(text))
    }

    async fn handshake(
        &self,
        ctx: &Ctx,
        id: &str,
        lane: &Arc<PluginLane>,
        loaded: &Loaded,
        until: Instant,
    ) -> Result<(), CallError> {
        if lane.is_ready() {
            return Ok(());
        }
        let _turn = timeout_at(until, lane.hello_turn().lock())
            .await
            .map_err(|_| {
                CallError::Timeout(format!("plugin {id} did not answer before its deadline"))
            })?;
        if lane.is_ready() {
            return Ok(());
        }
        let hello = self.hello_params(ctx, id, loaded)?;
        let wait = until
            .saturating_duration_since(Instant::now())
            .min(HELLO_DEADLINE);
        let reply = lane
            .process()
            .request("plugin.hello", hello.clone(), wait, None)
            .await;
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                if let Some(crash) = self.crashed(lane, id, "plugin.hello").await {
                    return Err(crash);
                }
                let message = format!("plugin {id} did not answer plugin.hello: {error}");
                self.refuse_handshake(id, &message).await;
                return Err(if matches!(error, ProcessError::Timeout) {
                    CallError::Timeout(message)
                } else {
                    CallError::Refused(message)
                });
            }
        };
        match check_hello(&reply, id, loaded) {
            Ok(()) => {
                let mut info = ready_info(&reply, &hello);
                // Only points the manifest declared are served; diagnostic always is.
                let mut served = vec![json!("diagnostic")];
                for point in reply["contributes"].as_array().into_iter().flatten() {
                    let name = point.as_str().unwrap_or("");
                    if name != "diagnostic"
                        && loaded.manifest.declared_points.contains(name)
                        && !served.contains(point)
                    {
                        served.push(point.clone());
                    }
                }
                info["served"] = Value::Array(served);
                self.live().hello_refused.remove(id);
                lane.mark_ready(Some(info));
                self.live().starting.remove(id);
                self.observer.event(id, &Lifecycle::Ready);
                Ok(())
            }
            Err(reason) => {
                let message = format!("plugin handshake refused: {reason}");
                self.refuse_handshake(id, &message).await;
                Err(CallError::Refused(message))
            }
        }
    }

    /// Stop the child and remember why. A refused or timed-out hello counts as a crash, so
    /// the backoff and the failing window apply and a later call does not respawn at once.
    async fn refuse_handshake(&self, id: &str, message: &str) {
        self.note(id, message);
        self.crashes.record(id);
        self.live()
            .hello_refused
            .insert(id.to_owned(), message.to_owned());
        self.live().starting.remove(id);
        self.observer.event(
            id,
            &Lifecycle::HandshakeRefused {
                reason: message.to_owned(),
            },
        );
        let _ = self.stop(id).await;
    }

    fn hello_params(&self, ctx: &Ctx, id: &str, loaded: &Loaded) -> Result<Value, CallError> {
        let config = pacer_plugin_ops::settings::effective_config(ctx, id)
            .map_err(|e| CallError::Unavailable(e.message))?;
        let (raw, _) = self
            .grants(ctx)
            .map_err(|e| CallError::Unavailable(e.message))?;
        Ok(json!({
            "protocol": VERSION,
            // Only what this host serves: nothing yet. Chunked results and the policy
            // features arrive with S2.12 and S2.13; a planner provider's install transaction is `plannerInstallTransactions` (A14).
            "features": HELLO_FEATURES,
            "pacer": self.cfg.pacer_version,
            "manifest": serde_json::to_value(&loaded.manifest.wire).unwrap_or(Value::Null),
            "config": config,
            "grants": raw["installed"].get(id).cloned().unwrap_or(Value::Null),
        }))
    }

    /// One request to plugin `id`, sealed by the registry's own [`Sealer`] (nothing issued
    /// unless a sealer says so).
    pub async fn call(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, CallError> {
        let seal = self.sealer.seal(id, method);
        self.call_sealed(ctx, id, method, params, deadline, seal)
            .await
    }

    /// One request to plugin `id`: starts the child if needed (gated, backoff honoured),
    /// runs the handshake once, then sends the call. The plugin's own `capability.*`
    /// requests during it are answered by a [`Session`] built from `seal`: only what the
    /// seal issues, the manifest declares and the person granted, until the deadline. On
    /// the deadline (or when the caller goes away) the plugin gets `$/cancel`, any child it
    /// spawned is killed with its process group, and the caller gets `plugin_timeout`.
    pub async fn call_sealed(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        deadline: Duration,
        seal: CallSeal,
    ) -> Result<Value, CallError> {
        let until = Instant::now() + deadline;
        // A seal that cannot be honoured never starts the plugin.
        seal.validate().map_err(|why| {
            CallError::Refused(format!("plugin {id}: the call seal was refused: {why}"))
        })?;
        if pacer_plugin_ops::bundled::is_bundled(id) {
            return self
                .call_builtin(ctx, id, method, params, deadline, seal)
                .await;
        }
        let (dir, loaded) = self.runnable(ctx, id)?;
        // A dropped call never leaves `starting` behind.
        let _starting = StartingGuard(self, id);
        let lane = self.start(id, &dir, &loaded, until).await?;
        self.handshake(ctx, id, &lane, &loaded, until).await?;
        let left = until.saturating_duration_since(Instant::now());
        let session = self.open_session(ctx, (id, method), &lane, &loaded, seal, left)?;
        let name = method.to_owned();
        // As in TypeScript, the calls of a reentrant plugin run together, each with its own token.
        let token = loaded
            .manifest
            .wire
            .reentrant
            .then(|| json!({"capabilityCall": uuid::Uuid::new_v4().to_string()}));
        let (stop, cancel) = tokio::sync::watch::channel(false);
        // The request runs in its own task so that a dropped caller still sends `$/cancel`.
        let task = tokio::spawn({
            let lane = lane.clone();
            let session = Arc::new(tokio::sync::Mutex::new(session));
            async move {
                // One call at a time per child (the lane's exclusive turn), within the deadline.
                let (_shared, _exclusive) = if token.is_some() {
                    (
                        Some(timeout_at(until, lane.gate().read()).await.ok()?),
                        None,
                    )
                } else {
                    (None, Some(lane.exclusive(until).await.ok()?))
                };
                let left = until.saturating_duration_since(Instant::now());
                let answering = session.clone();
                let reply = lane
                    .process()
                    .request_with_metadata(
                        &name,
                        params,
                        token,
                        left,
                        Some(&cancel),
                        move |cap, body, _| {
                            let session = answering.clone();
                            async move { session.lock().await.answer(&cap, body).await }
                        },
                    )
                    .await;
                let mut session = session.lock().await;
                let reply = match reply {
                    Ok(value) => session.assemble(value).map(Ok),
                    Err(error) => Ok(Err(error)),
                };
                session.revoke();
                Some(reply)
            }
        });
        let _cancel_on_drop = CancelOnDrop(stop);
        let reply = match task.await {
            Ok(Some(reply)) => reply?,
            Ok(None) => {
                return Err(CallError::Timeout(format!(
                    "plugin {id} was busy past the deadline of {method}"
                )));
            }
            Err(error) => {
                return Err(CallError::Unavailable(format!("plugin {id}: {error}")));
            }
        };
        match reply {
            Ok(value) => Ok(value),
            Err(ProcessError::Timeout) => Err(CallError::Timeout(format!(
                "plugin {id} did not answer {method} in time"
            ))),
            Err(error) => {
                if let Some(crash) = self.crashed(&lane, id, method).await {
                    return Err(crash);
                }
                Err(CallError::Unavailable(format!("plugin {id}: {error}")))
            }
        }
    }

    /// Start plugin `id` if needed (gated, backoff honoured), run the handshake once and say
    /// which features were negotiated. A policy call shapes its input by them (S2.13).
    pub async fn ready_features(
        &self,
        ctx: &Ctx,
        id: &str,
        deadline: Duration,
    ) -> Result<Vec<String>, CallError> {
        let until = Instant::now() + deadline;
        let (dir, loaded) = self.runnable(ctx, id)?;
        let _starting = StartingGuard(self, id);
        let lane = self.start(id, &dir, &loaded, until).await?;
        self.handshake(ctx, id, &lane, &loaded, until).await?;
        Ok(lane
            .ready_hello()
            .and_then(|h| h["features"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect())
    }

    /// Whether the running plugin `id` serves `point`: declared and named in its handshake.
    pub(crate) fn serves(&self, id: &str, point: &str) -> bool {
        let lane = self.live().lanes.get(id).cloned();
        lane.and_then(|l| l.ready_hello())
            .and_then(|h| h["served"].as_array().cloned())
            .is_some_and(|served| served.iter().any(|p| p == point))
    }

    /// The broker of one call, from the plugin's manifest, the person's grant and the seal.
    fn open_session(
        &self,
        ctx: &Ctx,
        (id, method): (&str, &str),
        lane: &Arc<PluginLane>,
        loaded: &Loaded,
        seal: CallSeal,
        left: Duration,
    ) -> Result<Session, CallError> {
        let unavailable = |m: String| CallError::Unavailable(m);
        let (raw, _) = self.grants(ctx).map_err(|e| unavailable(e.message))?;
        let granted: Vec<String> = raw["installed"][id]["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let features = lane
            .ready_hello()
            .and_then(|h| h["features"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let config = pacer_plugin_ops::settings::effective_config(ctx, id)
            .map_err(|e| unavailable(e.message))?;
        let observe = self.observe_for(ctx, id, lane, &loaded.manifest, &granted);
        Session::open(Opening {
            ctx,
            cfg: &self.cfg,
            plugin: id,
            method,
            manifest: loaded.manifest.clone(),
            observe,
            granted,
            features,
            config,
            seal,
            deadline: std::time::Instant::now() + left,
            budget: self.budget.clone(),
        })
        .map_err(|why| CallError::Refused(format!("plugin {id}: the call seal was refused: {why}")))
    }

    /// Stop plugin `id`'s child, if any (SIGTERM, then SIGKILL after the grace). Not a crash.
    pub async fn stop(&self, id: &str) -> Result<(), CoreError> {
        let lane = self.live().lanes.remove(id);
        self.live().starting.remove(id);
        self.drop_feed(id);
        let mut owner = self.owner.lock().await;
        if owner.find_plugin(id).is_some() {
            owner
                .terminate(id)
                .await
                .map_err(|e| core_error(Code::PluginUnavailable, e.to_string()))?;
        } else if let Some(lane) = lane {
            lane.process().term();
        }
        self.forget(id);
        self.observer.event(id, &Lifecycle::Stopped);
        Ok(())
    }

    /// `plugin.enable` clears the crash window, the backoff and any refused handshake.
    pub fn reset(&self, id: &str) {
        self.crashes.clear(id);
        let mut live = self.live();
        live.hello_refused.remove(id);
        live.last_error.remove(id);
    }

    /// Stop every child (service stop). Nothing starts afterwards.
    pub async fn shutdown(&self) {
        let lanes = self.owner.lock().await.close();
        self.live().lanes.clear();
        self.feeds.lock().clear();
        terminate_lanes(lanes).await;
        if self.cfg.sweep {
            crate::sweep::forget_all(&self.cfg.pacer_home);
        }
    }

    fn forget(&self, id: &str) {
        if self.cfg.sweep {
            crate::sweep::forget(&self.cfg.pacer_home, id);
        }
    }

    pub fn log_line(&self, id: &str, message: &str) {
        self.note(id, message);
    }

    /// A line in plugin `id`'s log under a caller's own tag (the workflow sync's
    /// diagnostics use `workflow`). Best effort.
    pub fn log_tagged(&self, id: &str, tag: &str, line: &str) {
        let _ = append_plugin_log(&guard::log_dir(&self.cfg.pacer_home), id, tag, line);
    }
}

/// The handshake's checks: identity, protocol major and version must match the manifest.
fn check_hello(reply: &Value, id: &str, loaded: &Loaded) -> Result<(), String> {
    let hello: HelloResult = serde_json::from_value(reply.clone())
        .map_err(|e| format!("malformed plugin.hello reply ({e})"))?;
    let major = hello
        .protocol
        .split('.')
        .next()
        .and_then(|p| p.parse::<u32>().ok());
    if major != Some(1) {
        return Err(format!(
            "plugin speaks protocol {}; this pacer serves {VERSION}",
            hello.protocol
        ));
    }
    if hello.id != id || hello.version != loaded.manifest.version {
        return Err("handshake identity does not match the manifest".into());
    }
    Ok(())
}

/// Removes the `starting` mark when the call that set it ends, however it ends.
struct StartingGuard<'a>(&'a Host, &'a str);

impl Drop for StartingGuard<'_> {
    fn drop(&mut self) {
        self.0.live().starting.remove(self.1);
    }
}

/// Tells the request task to send `$/cancel` when the caller goes away.
struct CancelOnDrop(tokio::sync::watch::Sender<bool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}
