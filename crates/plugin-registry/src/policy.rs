//! Policy plugins (S2.13): the hook the admission gate runs for an outside plugin that
//! contributes `policy`.
//!
//! `policy.before` runs at delegate, route and review. The plugin answers `allow`, `veto`
//! with a reason, or `amend`; an amendment may only restrict (it can never choose the
//! executor, placement only moves to `new`, a review cannot be amended). This module only
//! shapes the call and reads the verdict: the gate in `pacer-lifecycle` decides what a
//! failure means, and it fails CLOSED in closed mode:
//!
//! - a plugin that cannot be consulted (missing, refused manifest, no start gate, crashed,
//!   failing, no service) is `Unavailable`: closed mode answers `unavailable`, so a queued
//!   task waits and retries;
//! - a plugin that times out, answers something that is not a verdict, or amends what it
//!   may not is `Failed`: closed mode answers `not_allowed`;
//! - an unreadable or unsafe `policy-hmac.key` is a veto in both modes.
//!
//! A plugin that was not granted `tasks.read` never sees the goal or the repository: it gets
//! an empty goal, an opaque repository key and keyed hashes (the key is private to this
//! machine and to that plugin). Open mode records a warning and continues without the
//! plugin.

use crate::{
    Host,
    error::CallError,
    seal::{CallSeal, Caller},
};
use pacer_dispatch::engine_host::{EngineGuard, set_provider as engine_provider};
use pacer_endpoints::plugin::EndpointGuard;
use pacer_foundation::Ctx;
use pacer_lifecycle::policy::{
    AdapterError, PolicyHook, PolicyMode, PolicyPoint, PolicyProvider, PolicyReceipt, PolicyRole,
    ProviderGuard, set_provider,
};
use pacer_plugin_host::PolicyPrivacy;
use pacer_plugin_ops::consumers::ConsumerGuard;
use pacer_routing::classifier::{ClassifierGuard, set_classifier_provider};
use serde_json::{Value, json};
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// One plugin's share of a decision (TS `policy-evaluator.ts`: 3 s each, 10 s in all).
const EACH: Duration = Duration::from_secs(3);
const FEATURE_METADATA: &str = "policyRedactionMetadata";
const KINDS: [&str; 11] = [
    "boilerplate",
    "tests",
    "docs",
    "rename",
    "migration",
    "feature",
    "debug",
    "refactor",
    "performance",
    "unfamiliar-code",
    "research",
];

/// The service's answer to the gate, per granted plugin.
pub struct PluginPolicy {
    host: Arc<Host>,
    runtime: tokio::runtime::Handle,
}

/// What a service registers for its home: policy answers, decision engines, classifier adapters,
/// endpoint plugins, and the usage readers, notifiers and observation sources.
#[allow(dead_code)] // held for their `Drop`
pub struct Providers(
    ProviderGuard,
    EngineGuard,
    ClassifierGuard,
    EndpointGuard,
    ConsumerGuard,
);

/// Make the plugins of `host` answer policy decisions (and dispatch decision engines) until
/// the guard drops. Call from the service's runtime.
pub fn register(host: &Arc<Host>) -> Providers {
    let provider = Arc::new(PluginPolicy {
        host: host.clone(),
        runtime: tokio::runtime::Handle::current(),
    });
    let home = &host.config().pacer_home;
    let engines = engine_provider(home, Arc::new(crate::engine::PluginEngines(host.clone())));
    let classifiers = set_classifier_provider(
        home,
        Arc::new(crate::classifier::PluginClassifiers {
            host: host.clone(),
            runtime: tokio::runtime::Handle::current(),
        }),
    );
    let endpoints = crate::endpoint::register(host, tokio::runtime::Handle::current());
    Providers(
        set_provider(home, provider),
        engines,
        classifiers,
        endpoints,
        crate::consumers::register(host, tokio::runtime::Handle::current()),
    )
}

impl PluginPolicy {
    /// A granted plugin that cannot be verified: one activity line, then the role.
    fn unverified(&self, ctx: &Ctx, id: &str, why: &str) -> PolicyRole {
        let _ = pacer_store::append_activity(
            ctx,
            json!({"kind": "policy", "level": "warn",
                   "text": format!("plugin {id}: granted plugin cannot be verified ({why})")}),
        );
        PolicyRole::Unavailable(why.to_owned())
    }
}

impl PolicyProvider for PluginPolicy {
    fn resolve(&self, ctx: &Ctx, id: &str) -> PolicyRole {
        // No bundled plugin is a policy, and its row always has a readable manifest: a grant stored
        // under its id is ignored, whatever its `policy` key says (TS `policyUnavailable`).
        if pacer_plugin_ops::bundled::is_bundled(id) {
            return PolicyRole::NotPolicy;
        }
        if !self.host.is_serving() {
            return PolicyRole::Unavailable("plugins run only inside pacer serve".into());
        }
        let raw = pacer_plugin_ops::config::read_config(ctx).unwrap_or(Value::Null);
        let Some(found) = crate::builtin::find_folder(&self.host.config().pacer_home, id) else {
            // A folder that is gone: only a grant recorded as "not a policy" is skipped (TS
            // `policyUnavailable`); any other might have been one.
            if raw["installed"][id]["policy"] == false {
                return PolicyRole::NotPolicy;
            }
            return self.unverified(ctx, id, "its plugin folder is missing");
        };
        let loaded = match found.outcome {
            Ok(loaded) => loaded,
            Err(_) if raw["installed"][id]["policy"] == false => return PolicyRole::NotPolicy,
            // A manifest that cannot be read may have been a policy plugin.
            Err(reason) => return self.unverified(ctx, id, &format!("it is refused: {reason}")),
        };
        if !loaded.manifest.declared_points.contains("policy") {
            return PolicyRole::NotPolicy;
        }
        let capabilities: Vec<&str> = raw["installed"][id]["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let detail = capabilities.contains(&"tasks.read")
            && loaded
                .manifest
                .capabilities
                .iter()
                .any(|c| c.name.to_string() == "tasks.read");
        PolicyRole::Hook(Arc::new(PluginHook {
            host: self.host.clone(),
            runtime: self.runtime.clone(),
            ctx: ctx.clone(),
            id: id.to_owned(),
            closed: raw["policy"]["mode"] == "closed",
            detail,
        }))
    }
}

struct PluginHook {
    host: Arc<Host>,
    runtime: tokio::runtime::Handle,
    ctx: Ctx,
    id: String,
    closed: bool,
    /// Declared and granted `tasks.read`: the plugin sees the goal and the repository.
    detail: bool,
}

impl PolicyHook for PluginHook {
    fn id(&self) -> &str {
        &self.id
    }

    fn mode(&self) -> PolicyMode {
        if self.closed {
            PolicyMode::Closed
        } else {
            PolicyMode::Open
        }
    }

    fn decide(
        &self,
        point: PolicyPoint,
        input: &Value,
        deadline: Instant,
    ) -> Result<PolicyReceipt, AdapterError> {
        let left = deadline.saturating_duration_since(Instant::now()).min(EACH);
        if left.is_zero() {
            return self.noted(point, Err(AdapterError::Failed("deadline expired".into())));
        }
        // The call is async and the gate is not: run it on the service's runtime from a
        // plain thread, so it works whichever thread the gate was called on.
        let (tx, rx) = std::sync::mpsc::channel();
        let job = Job {
            host: self.host.clone(),
            ctx: self.ctx.clone(),
            id: self.id.clone(),
            detail: self.detail,
            point,
            input: input.clone(),
            left,
        };
        let runtime = self.runtime.clone();
        let spawned = std::thread::Builder::new()
            .name("policy-call".into())
            .spawn(move || {
                let _ = tx.send(runtime.block_on(job.run()));
            });
        let outcome = match spawned {
            Err(e) => Err(AdapterError::Unavailable(format!("no thread: {e}"))),
            Ok(_) => rx
                .recv_timeout(left + Duration::from_secs(2))
                .unwrap_or_else(|_| Err(AdapterError::Failed("it did not answer in time".into()))),
        };
        self.noted(point, outcome)
    }
}

impl PluginHook {
    /// One activity line for anything but an allow (TS `onVeto` and `onFailure`).
    fn noted(
        &self,
        point: PolicyPoint,
        outcome: Result<PolicyReceipt, AdapterError>,
    ) -> Result<PolicyReceipt, AdapterError> {
        let reason = match &outcome {
            Ok(_) => return outcome,
            Err(AdapterError::Veto(why) | AdapterError::Unavailable(why)) => why.clone(),
            Err(AdapterError::Failed(why) | AdapterError::Amendment(why)) => why.clone(),
        };
        let text: String = format!("plugin {}: {}: {}", self.id, point.name(), reason)
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(400)
            .collect();
        let _ = pacer_store::append_activity(
            &self.ctx,
            json!({"kind": "policy", "level": "warn", "text": text}),
        );
        outcome
    }
}

struct Job {
    host: Arc<Host>,
    ctx: Ctx,
    id: String,
    detail: bool,
    point: PolicyPoint,
    input: Value,
    left: Duration,
}

fn failed(error: CallError) -> AdapterError {
    match error {
        CallError::Timeout(_) => AdapterError::Failed("it did not answer in time".into()),
        other => AdapterError::Unavailable(other.message().to_owned()),
    }
}

impl Job {
    async fn run(self) -> Result<PolicyReceipt, AdapterError> {
        let started = Instant::now();
        let features = self
            .host
            .ready_features(&self.ctx, &self.id, self.left)
            .await
            .map_err(failed)?;
        let metadata = features.iter().any(|f| f == FEATURE_METADATA);
        let params = json!({"decision": self.point.name(), "input": self.input});
        let wire = if self.detail {
            params
        } else {
            self.redact(&params, metadata)?
        };
        let left = self.left.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(AdapterError::Failed("it did not answer in time".into()));
        }
        let seal = CallSeal {
            caller: Caller::System,
            ..CallSeal::default()
        };
        let verdict = self
            .host
            .call_sealed(&self.ctx, &self.id, "policy.before", wire, left, seal)
            .await
            .map_err(failed)?;
        let input = amended(self.point, &self.input, &verdict)?;
        Ok(PolicyReceipt { input })
    }

    /// The goal and the repository never reach a plugin that cannot read tasks.
    fn redact(&self, params: &Value, metadata: bool) -> Result<Value, AdapterError> {
        let home = &self.host.config().pacer_home;
        let key = home.join("state/policy-hmac.key");
        let key_error = || {
            AdapterError::Veto(format!(
                "Policy hash key cannot be accessed safely (it must be a 32-byte file of mode 0600 at {}, in a directory only you can enter; fix the mode, or remove the file to make a new key)",
                key.display()
            ))
        };
        if !key_dir_private(home) {
            return Err(key_error());
        }
        PolicyPrivacy::load(home)
            .and_then(|privacy| privacy.redact(&self.id, params, false, metadata))
            .map_err(|_| key_error())
    }
}

/// An existing key lives in a directory only its owner can enter. (Creating a key makes the
/// directory private; a key that was left in an open one may have been read or replaced.)
fn key_dir_private(home: &Path) -> bool {
    let dir = home.join("state");
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return true;
    };
    if !meta.is_dir() || meta.uid() != nix::unistd::Uid::current().as_raw() {
        return false;
    }
    let key_exists = std::fs::symlink_metadata(dir.join("policy-hmac.key")).is_ok();
    !key_exists || meta.permissions().mode() & 0o077 == 0
}

fn text(reason: &str) -> String {
    reason
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The input the verdict leaves behind, or why the verdict cannot be used.
fn amended(point: PolicyPoint, input: &Value, verdict: &Value) -> Result<Value, AdapterError> {
    let bad = |why: &str| AdapterError::Failed(why.to_owned());
    let object = verdict.as_object().ok_or_else(|| bad("invalid verdict"))?;
    if object
        .keys()
        .any(|k| !["verdict", "reason", "amend"].contains(&k.as_str()))
    {
        return Err(bad("invalid verdict"));
    }
    let reason = match object.get("reason") {
        None => None,
        Some(Value::String(s)) if s.chars().count() <= 512 => Some(text(s)),
        Some(_) => return Err(bad("invalid verdict reason")),
    };
    match (
        object.get("verdict").and_then(Value::as_str),
        object.get("amend"),
    ) {
        (Some("allow"), None) => Ok(input.clone()),
        (Some("veto"), None) => Err(AdapterError::Veto(
            reason.unwrap_or_else(|| "Policy vetoed decision".into()),
        )),
        (Some("amend"), Some(Value::Object(amend))) => match point {
            PolicyPoint::Review => Err(AdapterError::Amendment(
                "Review amendments are forbidden".into(),
            )),
            PolicyPoint::Delegate => delegate_amendment(input, amend),
            PolicyPoint::Route => route_amendment(input, amend),
        },
        _ => Err(bad("invalid verdict")),
    }
}

fn delegate_amendment(
    input: &Value,
    amend: &serde_json::Map<String, Value>,
) -> Result<Value, AdapterError> {
    let bad = |why: &str| AdapterError::Amendment(why.to_owned());
    if amend
        .keys()
        .any(|k| !["kind", "requestedExecutor", "placement"].contains(&k.as_str()))
    {
        return Err(bad("invalid delegate amendment"));
    }
    // Policy may only restrict: routing stays host-owned and isolation never weakens.
    if let Some(executor) = amend.get("requestedExecutor")
        && executor != &input["requestedExecutor"]
    {
        return Err(bad(
            "Executor amendments are refused: the host chooses the executor",
        ));
    }
    if let Some(placement) = amend.get("placement")
        && placement != &input["placement"]
        && placement != "new"
    {
        return Err(bad(
            "Placement amendments may only move to an isolated worktree",
        ));
    }
    if let Some(kind) = amend.get("kind")
        && !kind.is_null()
        && kind.as_str().is_none_or(|k| !KINDS.contains(&k))
    {
        return Err(bad("invalid kind amendment"));
    }
    let mut next = input.clone();
    for (key, value) in amend {
        next[key] = value.clone();
    }
    Ok(next)
}

fn route_amendment(
    input: &Value,
    amend: &serde_json::Map<String, Value>,
) -> Result<Value, AdapterError> {
    let bad = |why: &str| AdapterError::Amendment(why.to_owned());
    let remove = match (amend.len(), amend.get("exclude").and_then(Value::as_array)) {
        (1, Some(remove)) => remove,
        _ => return Err(bad("invalid route amendment")),
    };
    let candidates = input["candidates"]
        .as_array()
        .ok_or_else(|| bad("invalid route candidates"))?;
    if remove.iter().any(|id| !candidates.contains(id)) {
        return Err(bad("Unknown candidate exclusion"));
    }
    let mut next = input.clone();
    next["candidates"] = json!(
        candidates
            .iter()
            .filter(|id| !remove.contains(id))
            .collect::<Vec<_>>()
    );
    Ok(next)
}
