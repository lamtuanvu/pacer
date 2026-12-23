//! The capability broker of one call: what an outside plugin may ask the host for while
//! its call is pending, and the one place every such request is judged.
//!
//! Each request passes, in order: the method allowlist (below), the plugin's declaration
//! in its manifest, the person's grant, the call's seal ([`CallSeal`]: exact paths,
//! executables, hosts), the manifest's declared scopes, and the call deadline. A refusal
//! is `capability_denied` and an activity record; the plugin learns nothing else. The
//! effects (descriptor-pinned reads and writes, pinned executables with a scrubbed
//! environment, HTTP with no redirects and an injected bearer the plugin never sees) are
//! those of `pacer-plugin-capabilities`; this module only decides what may reach them.
//!
//! Every method not listed here is denied, so a capability that outside plugins do not
//! have (`secrets.resolve`, worktree, orca, hosts and assistant tools, which TypeScript
//! also issues no resource for to a folder plugin) fails closed. `identity.sign` is answered
//! by [`Session::identity_sign`], as the TypeScript host answers it.

use crate::{
    error::CallError,
    host::HostConfig,
    observe::{self, Observe},
    seal::{CallDelegate, CallSeal, Caller, CommandGuard, DELEGATED},
    signing,
    staging::{ResultStaging, StagingBudget},
    tree::TreeBroker,
    usage_state::UsageState,
};
use pacer_foundation::Ctx;
use pacer_plugin_capabilities::{CapabilityBroker, CapabilityEffect, NativeHttp, NativeProcess};
use pacer_plugin_host::{
    AuthorityError, BrokerError, CallAuthority, CredentialBindings, ParsedManifest, ScopeRoots,
};
use pacer_plugin_runtime::append_plugin_log;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

/// The methods an outside plugin may call, and nothing else.
pub const BROKERED: &[&str] = &[
    "capability.log",
    "capability.config.get",
    "capability.fs.read",
    "capability.fs.stat",
    "capability.fs.readRange",
    "capability.fs.write",
    "capability.fs.mkdir",
    "capability.fs.remove",
    "capability.fs.beginWrite",
    "capability.fs.writeChunk",
    "capability.fs.commitWrite",
    "capability.fs.releaseWrite",
    "capability.process.spawn",
    "capability.process.outputChunk",
    "capability.net.http",
    "capability.net.http.body.begin",
    "capability.net.http.body.stageChunk",
    "capability.net.http.body.readChunk",
    "capability.net.http.body.release",
    "capability.secrets.check",
];

/// Why `canvas.projects` cannot report a built screen: the renderer is not ported.
const NO_BROWSER: &str =
    "This build of pacer cannot load a built screen yet. Compare it with the board yourself.";

/// Most refusals recorded in the activity log for one call.
const MAX_RECORDS: usize = 10;

/// `log` and `config.get`, the only effects that need no seal.
struct HostEffect {
    config: Value,
    log_dir: PathBuf,
    plugin: String,
}

/// One log line: control characters are blanked so a plugin cannot forge a second line.
fn log_text(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl CapabilityEffect for HostEffect {
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, BrokerError> {
        match method {
            "capability.log" => {
                let level = params["level"]
                    .as_str()
                    .ok_or(BrokerError::Invalid("log level"))?;
                let message = params["message"]
                    .as_str()
                    .ok_or(BrokerError::Invalid("log message"))?;
                let _ = append_plugin_log(&self.log_dir, &self.plugin, level, &log_text(message));
                Ok(json!({"ok": true}))
            }
            "capability.config.get" => Ok(json!({"config": self.config})),
            _ => Err(AuthorityError::Denied(format!("{method} has no effect here")).into()),
        }
    }
}

/// What a session is built from.
pub struct Opening<'a> {
    pub ctx: &'a Ctx,
    pub cfg: &'a HostConfig,
    pub plugin: &'a str,
    /// The method the call runs (chunked results are allowed for `usage.read` only).
    pub method: &'a str,
    pub manifest: ParsedManifest,
    /// Task reads and events for policy plugins, when the service has a source.
    pub(crate) observe: Option<Observe>,
    /// Capability names the person granted.
    pub granted: Vec<String>,
    /// Features negotiated in the hello (offered by the host and answered by the plugin).
    pub features: Vec<String>,
    pub config: Value,
    pub seal: CallSeal,
    pub deadline: Instant,
    /// The host-wide staging budget every call draws its chunked results from.
    pub budget: std::sync::Arc<StagingBudget>,
}

pub struct Session {
    broker: CapabilityBroker,
    effect: HostEffect,
    ctx: Ctx,
    plugin: String,
    caller: Caller,
    chunked: bool,
    staging: ResultStaging,
    recorded: usize,
    declared: Vec<String>,
    /// The signing purposes the manifest declares for `identity.sign`, when it declares it.
    sign_scopes: Option<Vec<String>>,
    granted: Vec<String>,
    trees: Option<TreeBroker>,
    state: Option<UsageState>,
    observation: Option<Admission>,
    delegate: Option<Arc<dyn CallDelegate>>,
    command_guard: Option<CommandGuard>,
    /// This call was issued a folder of logs, so it may list it.
    lists: bool,
    /// This call names a canvas project the caller may use.
    canvas: bool,
}

/// What lets this call observe: the source and the checks made once, at opening.
struct Admission {
    observe: Observe,
    /// `tasks.read` and `events.subscribe`: declared, granted, negotiated, admitted call.
    tasks: bool,
    events: bool,
}

fn rpc(code: &str, message: impl Into<String>) -> Value {
    json!({"code": -32000, "message": message.into(), "data": {"code": code}})
}

/// A method name safe to put in a log line (the plugin chose it).
fn printable(method: &str) -> &str {
    if method.len() <= 64
        && method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/$-".contains(&b))
    {
        method
    } else {
        "<unnamed>"
    }
}

/// The native read and write errors that mean the issued file or root is not what it was.
fn identity_refusal(why: &str) -> bool {
    (why.starts_with("read ") && !matches!(why, "read glob" | "read file name" | "read seek"))
        || matches!(why, "expected file identity changed")
}

/// The native read errors that mean the file changed under a range read.
fn range_conflict(why: &str) -> bool {
    matches!(
        why,
        "expected file identity changed" | "read contents changed" | "read changed"
    )
}

fn bindings(seal: &crate::seal::CallSeal) -> Result<CredentialBindings, BrokerError> {
    let mut out = CredentialBindings::default();
    for (reference, value) in &seal.credentials {
        out.bind_value(reference, Some(value.clone()))?;
    }
    for (reference, read) in &seal.lazy_credentials {
        let read = std::sync::Arc::clone(read);
        out.bind(
            reference,
            Box::new(move || {
                let read = std::sync::Arc::clone(&read);
                Box::pin(
                    async move { read().map_err(|_| BrokerError::Invalid("credential lookup")) },
                )
            }),
        )?;
    }
    Ok(out)
}

impl Session {
    /// A broker for one call. An error means the seal cannot be honoured; the plugin is
    /// not asked to do the call.
    pub fn open(input: Opening<'_>) -> Result<Self, String> {
        let Opening {
            ctx,
            cfg,
            plugin,
            method,
            manifest,
            observe,
            granted,
            features,
            config,
            seal,
            deadline,
            budget,
        } = input;
        seal.validate()?;
        // Observations: a negotiated feature, a declared and granted capability, and a call
        // the gate or the doctor made for the person or the service (never for a task).
        let admitted = features.iter().any(|f| f == "policyObservations")
            && matches!(method, "policy.before" | "diagnostic.ping")
            && seal.caller != Caller::Task
            && ctx.env.get("PACER_WORK_GRANT").is_none_or(String::is_empty);
        let allowed = |name: &str| {
            admitted
                && granted.iter().any(|g| g == name)
                && manifest
                    .capabilities
                    .iter()
                    .any(|c| c.name.to_string() == name)
        };
        let observation = observe.map(|observe| Admission {
            observe,
            tasks: allowed("tasks.read"),
            events: allowed("events.subscribe"),
        });
        let declared: Vec<String> = manifest
            .wire
            .capabilities
            .iter()
            .map(|c| c.name.to_string())
            .collect();
        let sign_scopes = manifest
            .wire
            .capabilities
            .iter()
            .find(|c| c.name.to_string() == "identity.sign")
            .map(|c| {
                c.scopes
                    .iter()
                    .filter_map(|s| serde_json::to_value(s).ok()?.as_str().map(str::to_owned))
                    .collect()
            });
        let trees = if seal.trees.is_empty() {
            None
        } else {
            Some(
                TreeBroker::prepare(&cfg.home, &cfg.pacer_home, &seal.trees, deadline)
                    .map_err(|e| e.message)?,
            )
        };
        let state = if seal.stores.is_empty() {
            None
        } else {
            Some(
                UsageState::prepare(&cfg.pacer_home, &seal.stores, budget.clone(), deadline)
                    .map_err(|e| e.message)?,
            )
        };
        let granted_names = granted.clone();
        let mut resources = seal.resources.clone();
        // The seal pins executables by absolute path; the plugin names them bare.
        let mut selected = HashMap::new();
        for command in &mut resources.commands {
            let exe = command.argv[0].clone();
            let name = Path::new(&exe)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("an issued command has no executable name")?
                .to_owned();
            // A bare name is a program that was not found (`CallSeal::endpoint_test`).
            if exe != name {
                selected.insert(name.clone(), exe);
            }
            command.argv[0] = name;
        }
        // TS parity: only `usage.read` and a planner's prepared plan may come back chunked.
        let chunked = (method == "usage.read"
            || (seal.delegate.is_some()
                && matches!(method, "planner.install" | "planner.uninstall")))
            && features.iter().any(|f| f == "chunkedResults");
        // A folder plugin granted `net.http` may declare `*` (TS `explicitWildcardGrant`); the hosts
        // issued to the call still bound every request.
        let wildcard = granted.iter().any(|g| g == "net.http")
            && !pacer_plugin_ops::bundled::is_bundled(plugin);
        let authority = CallAuthority::new(resources.clone(), granted, deadline);
        let mut broker = CapabilityBroker::new(manifest, authority, features);
        broker.set_explicit_http_wildcard_grant(wildcard);
        broker.set_scope_roots(ScopeRoots {
            home: Some(cfg.home.display().to_string()),
            pacer_home: Some(cfg.pacer_home.display().to_string()),
            account_home: seal.account_home.as_ref().map(|p| p.display().to_string()),
        });
        let deny = |e: BrokerError| e.to_string();
        if !resources.reads.is_empty() {
            broker = broker.with_native_read(&resources.reads).map_err(deny)?;
        }
        if !resources.writes.is_empty() {
            let root = seal
                .write_root
                .as_deref()
                .ok_or("writes need a write root")?;
            broker = broker
                .with_native_write(root, &resources.writes)
                .map_err(deny)?;
        }
        if !resources.commands.is_empty() {
            // Commands without an environment of their own get only these two names.
            let env = if seal.feature.is_some() {
                // The broker keeps only the names TypeScript passes to that program.
                ctx.env.clone()
            } else {
                HashMap::from([
                    ("PATH".to_owned(), cfg.path.clone()),
                    ("HOME".to_owned(), cfg.home.display().to_string()),
                ])
            };
            let account = seal.account_home.as_ref().map(|p| p.display().to_string());
            let process = NativeProcess::prepare_account(
                &resources.commands,
                &selected,
                &env,
                account.as_deref(),
            )
            .map_err(deny)?
            .with_credentials(bindings(&seal).map_err(deny)?);
            broker = broker.with_native_process(process);
        }
        // A credential bound for a command's environment must also answer `secrets.check`;
        // with no HTTP issued, `net.http` itself stays denied by the authority.
        if resources.http.is_some()
            || !seal.credentials.is_empty()
            || !seal.lazy_credentials.is_empty()
        {
            let http = NativeHttp::new(bindings(&seal).map_err(deny)?).map_err(deny)?;
            broker = broker.with_native_http(http);
        }
        Ok(Self {
            broker,
            effect: HostEffect {
                config,
                log_dir: crate::guard::log_dir(&cfg.pacer_home),
                plugin: plugin.to_owned(),
            },
            ctx: ctx.clone(),
            plugin: plugin.to_owned(),
            caller: seal.caller,
            chunked,
            staging: ResultStaging::with_budget(budget),
            recorded: 0,
            observation,
            declared,
            sign_scopes,
            granted: granted_names,
            trees,
            state,
            delegate: seal.delegate.clone(),
            command_guard: seal.endpoint_test.clone(),
            lists: resources.reads.iter().any(|r| r.kind == "codex-logs"),
            canvas: seal.canvas.is_some(),
        })
    }

    /// One refusal in the activity log, bounded per call. `what` is host text.
    async fn record(&mut self, method: &str, what: &str) {
        if self.recorded >= MAX_RECORDS {
            return;
        }
        self.recorded += 1;
        let text = format!(
            "plugin {}: {} was denied for a {} call: {}",
            self.plugin,
            printable(method),
            self.caller.as_str(),
            what
        );
        let ctx = self.ctx.clone();
        let _ = tokio::task::spawn_blocking(move || {
            pacer_store::append_activity(
                &ctx,
                json!({"kind": "plugin_state", "level": "warn", "text": text}),
            )
        })
        .await;
    }

    /// `tasks.read`, `tasks.list` and `events.subscribe`: refused unless admitted at opening.
    async fn observe(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        let events = method == "capability.events.subscribe";
        let Some(admission) = self
            .observation
            .as_ref()
            .filter(|a| if events { a.events } else { a.tasks })
        else {
            self.record(method, "observation is not granted for this call")
                .await;
            return Err(rpc(
                "capability_denied",
                format!("capability is not granted: {}", printable(method)),
            ));
        };
        let invalid = || rpc("invalid_input", "invalid observation parameters");
        if events {
            let types = observe::event_types(&params).ok_or_else(invalid)?;
            let subscribe = admission.observe.subscribe.clone();
            return match subscribe(types) {
                Ok(token) => Ok(observe::acknowledgement(&token)),
                Err(why) => {
                    self.record(method, &why).await;
                    Err(rpc("capability_denied", "the subscription was refused"))
                }
            };
        }
        let (id, states, limit) = observe::task_params(method, &params).ok_or_else(invalid)?;
        let source = admission.observe.source.clone();
        let read = match id {
            Some(id) => source.task(&self.ctx, &id).await,
            None => source.tasks(&self.ctx, states, limit).await,
        };
        match read {
            Ok(value) if value.to_string().len() <= observe::MAX_RESULT => Ok(value),
            Ok(_) => Err(rpc("too_large", "task result exceeds transport envelope")),
            Err(why) => {
                self.record(method, &why).await;
                Err(rpc("plugin_unavailable", "tasks cannot be read now"))
            }
        }
    }

    /// Answer one request the plugin made during its call. `Err` is the error object sent
    /// back; a refusal never says more than which rule refused.
    pub async fn answer(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        if method == "$/resultChunk" {
            if !self.chunked {
                self.record(method, "chunked results were not negotiated")
                    .await;
                return Err(rpc(
                    "capability_denied",
                    "result chunk does not belong to an active negotiated request",
                ));
            }
            return self
                .staging
                .stage_params(&params)
                .map_err(|e| rpc("invalid_input", e.message()));
        }
        if matches!(
            method,
            "capability.tasks.read" | "capability.tasks.list" | "capability.events.subscribe"
        ) {
            return self.observe(method, params).await;
        }
        if method.starts_with("capability.fs.tree.")
            || method.starts_with("capability.usage.state.")
        {
            return self.scoped(method, &params).await;
        }
        if method.starts_with("capability.canvas.") {
            return self.canvas(method).await;
        }
        if method == "capability.identity.sign" {
            return self.identity_sign(params).await;
        }
        if let Some(delegate) = self.delegate.clone()
            && let Some((_, capability)) = DELEGATED.iter().find(|(m, _)| *m == method)
        {
            return self.delegated(&delegate, method, capability, params).await;
        }
        let listed = self.lists && method == "capability.fs.list";
        if !listed && !BROKERED.contains(&method) {
            self.record(method, "not available to outside plugins")
                .await;
            return Err(rpc(
                "capability_denied",
                format!("capability is not granted: {}", printable(method)),
            ));
        }
        if method == "capability.process.spawn"
            && let Some(guard) = &self.command_guard
        {
            match guard(params["argv"][0].as_str().unwrap_or_default()) {
                Ok(None) => {}
                Ok(Some((name, value))) => self.broker.replace_command_env(&name, value),
                Err(why) => {
                    self.record(method, &why).await;
                    return Err(rpc("capability_denied", why));
                }
            }
        }
        match self.broker.handle(method, params, &mut self.effect).await {
            Ok(value) => Ok(value),
            Err(error) => {
                let (code, denied) = match &error {
                    BrokerError::Authority(AuthorityError::Expired) => ("plugin_timeout", false),
                    BrokerError::Authority(_) => ("capability_denied", true),
                    // A file that is not what was issued (a link, a swap, a vanished root) is
                    // a refusal, and recorded, as in TS.
                    // A usage reader that reads a file in ranges retries on `conflict`: a file
                    // that is no longer the one it was shown is that, not a denial (TS parity).
                    BrokerError::Invalid(why)
                        if method == "capability.fs.readRange" && range_conflict(why) =>
                    {
                        ("conflict", false)
                    }
                    BrokerError::Invalid(why) if identity_refusal(why) => {
                        ("capability_denied", true)
                    }
                    BrokerError::Invalid(_) => ("invalid_input", false),
                    BrokerError::Timeout => ("plugin_timeout", false),
                    BrokerError::Effect(_) => ("plugin_unavailable", false),
                    _ => ("capability_denied", true),
                };
                if denied {
                    self.record(method, &error.to_string()).await;
                }
                Err(rpc(code, error.to_string()))
            }
        }
    }

    /// `identity.sign`, as the TypeScript host answers it: declared, granted, a well-formed
    /// request, a declared purpose, then the machine key. Each refusal is audited in the
    /// identity log and, when it is a denial, recorded in the activity log.
    async fn identity_sign(&mut self, params: Value) -> Result<Value, Value> {
        const METHOD: &str = "capability.identity.sign";
        let ctx = self.ctx.clone();
        let plugin = self.plugin.clone();
        let audit = {
            let (ctx, plugin) = (ctx.clone(), plugin.clone());
            move |purpose: String, payload: Option<Vec<u8>>, reason: &'static str| {
                pacer_machine_ops::machine_identity::audit_refusal(
                    &ctx,
                    &plugin,
                    &purpose,
                    payload.as_deref(),
                    reason,
                );
            }
        };
        let Some(scopes) = self.sign_scopes.clone() else {
            audit(
                signing::audited_purpose(&params),
                None,
                "capability not declared",
            );
            self.record(METHOD, "not declared").await;
            return Err(rpc(
                "capability_denied",
                format!("plugin {plugin} did not declare identity.sign"),
            ));
        };
        if let Err(error) = self.broker.authority().granted("identity.sign") {
            audit(
                signing::audited_purpose(&params),
                None,
                "capability not granted",
            );
            self.record(METHOD, "not granted").await;
            return Err(rpc("capability_denied", error.to_string()));
        }
        let request = match signing::parse(&params) {
            Ok(request) => request,
            Err(issues) => {
                audit(signing::audited_purpose(&params), None, "invalid request");
                return Err(rpc("invalid_input", issues));
            }
        };
        if !scopes.contains(&request.purpose) {
            audit(
                request.purpose.clone(),
                Some(request.payload.clone()),
                "purpose not declared",
            );
            self.record(METHOD, "purpose not declared").await;
            return Err(rpc(
                "capability_denied",
                format!(
                    "identity.sign purpose {} is not declared in the manifest",
                    request.purpose
                ),
            ));
        }
        let deadline = self.broker.authority().deadline();
        let work = tokio::task::spawn_blocking({
            let (ctx, plugin) = (ctx.clone(), plugin.clone());
            move || signing::sign(&ctx, &plugin, &request)
        });
        let outcome = match tokio::time::timeout_at(deadline.into(), work).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => return Err(rpc("plugin_unavailable", "signing did not finish")),
            Err(_) => {
                return Err(rpc(
                    "plugin_timeout",
                    format!("{METHOD} passed its capability deadline"),
                ));
            }
        };
        match outcome {
            Ok(value) => Ok(value),
            Err((code, message, denied)) => {
                if denied {
                    self.record(METHOD, "home looks copied").await;
                }
                Err(rpc(code, message))
            }
        }
    }

    /// A planner call's reads, listings and commands: the capability must be declared and
    /// granted, then the call's delegate (the trusted code that made the call) answers.
    async fn delegated(
        &mut self,
        delegate: &Arc<dyn CallDelegate>,
        method: &str,
        capability: &str,
        params: Value,
    ) -> Result<Value, Value> {
        let allowed = self.declared.iter().any(|d| d == capability)
            && self.granted.iter().any(|g| g == capability);
        if !allowed {
            self.record(method, "not declared or granted").await;
            return Err(rpc(
                "capability_denied",
                format!("capability is not granted: {}", printable(method)),
            ));
        }
        match delegate.answer(method, params).await {
            Ok(value) => Ok(value),
            Err((code, message)) => {
                if code == "capability_denied" {
                    self.record(method, &message).await;
                }
                Err(rpc(&code, message))
            }
        }
    }

    /// `canvas.projects` (`src/plugins/capability-canvas.ts`), for the project the call names. The two
    /// methods need pacer's own browser to load the built screen, which this build does not have: the
    /// report says so as TypeScript does with no browser installed, and a result is recorded only for a
    /// report of the same call.
    async fn canvas(&mut self, method: &str) -> Result<Value, Value> {
        let has = |names: &[String]| names.iter().any(|n| n == "canvas.projects");
        let refusal = if !has(&self.declared) || !has(&self.granted) {
            Some(format!("capability is not granted: {}", printable(method)))
        } else if !self.canvas {
            Some("this call names no canvas project".to_owned())
        } else {
            None
        };
        if let Some(why) = refusal {
            self.record(method, &why).await;
            return Err(rpc("capability_denied", why));
        }
        Err(match method {
            "capability.canvas.urlReport" => {
                let mut error = rpc("unavailable", "no_renderer");
                error["data"]["hint"] = json!(NO_BROWSER);
                error
            }
            "capability.canvas.verifyRecord" => rpc(
                "not_allowed",
                "no built screen was reported for this board in this call; a result is recorded only for one the host reported",
            ),
            _ => rpc(
                "unknown_op",
                format!("unknown host method {}", printable(method)),
            ),
        })
    }

    /// `fs.tree` and `usage.state`: declared, granted, issued to this call, then answered.
    async fn scoped(&mut self, method: &str, params: &Value) -> Result<Value, Value> {
        let capability = if method.starts_with("capability.fs.tree.") {
            "fs.tree"
        } else {
            "usage.state"
        };
        let known = match capability {
            "fs.tree" => matches!(
                method,
                "capability.fs.tree.roots"
                    | "capability.fs.tree.list"
                    | "capability.fs.tree.read"
                    | "capability.fs.tree.write"
            ),
            _ => matches!(
                method,
                "capability.usage.state.begin"
                    | "capability.usage.state.readChunk"
                    | "capability.usage.state.stageChunk"
                    | "capability.usage.state.commit"
                    | "capability.usage.state.release"
            ),
        };
        let allowed = known
            && self.declared.iter().any(|d| d == capability)
            && self.granted.iter().any(|g| g == capability);
        if !allowed {
            self.record(method, "not declared, granted or known").await;
            return Err(rpc(
                "capability_denied",
                format!("capability is not granted: {}", printable(method)),
            ));
        }
        let outcome: Result<Value, (&str, String, bool)> = if capability == "fs.tree" {
            match &self.trees {
                None => Err((
                    "capability_denied",
                    "no directory was granted to this call".into(),
                    true,
                )),
                Some(broker) => broker
                    .answer(method, params)
                    .map_err(|e| (e.code, e.message, e.code == "capability_denied")),
            }
        } else {
            match &mut self.state {
                None => Err((
                    "capability_denied",
                    "usage state was not issued for this call".into(),
                    true,
                )),
                Some(state) => state
                    .answer(method.trim_start_matches("capability.usage.state."), params)
                    .map_err(|e| (e.code, e.message, e.code == "capability_denied")),
            }
        };
        match outcome {
            Ok(value) => Ok(value),
            Err((code, message, record)) => {
                if record {
                    self.record(method, &message).await;
                }
                Err(rpc(code, message))
            }
        }
    }

    /// The result of the call: a chunked result is assembled from what was staged; a plain
    /// one is refused once a transfer began, and a completion with no transfer is refused.
    pub fn assemble(&mut self, value: Value) -> Result<Value, CallError> {
        let refuse = |why: &str| CallError::Refused(why.to_owned());
        let envelope = value
            .as_object()
            .is_some_and(|o| o.contains_key("_chunkedResult"));
        if envelope {
            let bytes = ResultStaging::completion(&value)
                .filter(|_| self.chunked && self.staging.started())
                .ok_or_else(|| refuse("incomplete or unnegotiated chunked result"))?;
            return self.staging.finish(bytes).map_err(|e| refuse(e.message()));
        }
        if self.staging.started() {
            return Err(refuse("incomplete or unnegotiated chunked result"));
        }
        Ok(value)
    }

    /// End the call's authority: nothing issued works afterwards, and a running child is
    /// killed with its process group.
    pub fn revoke(&mut self) {
        self.broker.revoke();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.broker.revoke();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_plugin_host::parse_manifest;
    use std::time::Duration;

    /// The session refuses `identity.sign` when the capability is declared but not granted to the
    /// call, and the refusal is audited. (The host never starts such a plugin; this is the check
    /// behind that.)
    #[tokio::test]
    async fn identity_sign_declared_but_not_granted_is_refused_and_audited() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let pacer_home = home.join("pacer-home");
        std::fs::create_dir_all(&pacer_home).unwrap();
        let ctx = Ctx::with(home, pacer_home.clone(), HashMap::new(), 0.0);
        let cfg = HostConfig::from_ctx(&ctx, None, false);
        let manifest = parse_manifest(json!({
            "id": "fx-g", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
            "capabilities": [{"name": "identity.sign", "scopes": ["fx-sign"]}]
        }))
        .unwrap();
        let mut session = Session::open(Opening {
            ctx: &ctx,
            cfg: &cfg,
            plugin: "fx-g",
            method: "diagnostic.ping",
            manifest,
            observe: None,
            granted: vec![],
            features: vec![],
            config: json!({}),
            seal: CallSeal::none(Caller::Operator),
            deadline: Instant::now() + Duration::from_secs(10),
            budget: StagingBudget::new(1 << 20),
        })
        .unwrap();
        let answer = session
            .answer(
                "capability.identity.sign",
                json!({"purpose": "fx-sign", "payload": "aGVsbG8="}),
            )
            .await
            .unwrap_err();
        assert_eq!(answer["data"]["code"], "capability_denied", "{answer}");
        let audit = std::fs::read_to_string(pacer_home.join("logs/identity-audit.jsonl")).unwrap();
        assert!(audit.contains("capability not granted"), "{audit}");
        assert!(!audit.contains("\"signed\""), "{audit}");
    }
}
