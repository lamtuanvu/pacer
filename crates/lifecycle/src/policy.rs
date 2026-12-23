//! `PolicyHook` and the gate that applies it (R28a, design §3.4).
//!
//! `applyPolicy` gates `delegate`, `route` and `review`
//! (`src/plugins/policy-evaluator.ts`, `src/tasks/creation-admission.ts:55`,
//! `src/core/tasks.ts:275`). S1 compiles no built-in hook, so a policy plugin that is
//! installed has nothing to run it:
//! - closed mode refuses `delegate` and `review` as `unavailable`, and the drain holds
//!   `waiting_retry` instead of failing the task;
//! - open mode carries a warning and decides without the plugin.
//!
//! S2.13's plugin-backed hooks plug in behind the same trait: a [`PolicyProvider`] set by
//! the service answers, per installed plugin, with a hook, "not a policy plugin" or
//! "cannot be consulted". With no provider nothing can run a policy and the rules above hold.
use pacer_foundation::Ctx;
use pacer_plugin_ops::bundled::is_bundled;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};

/// The message of every closed-mode refusal for a policy nothing can run.
pub const POLICY_UNAVAILABLE: &str = "policy plugin unavailable in this build";

/// The refusal of a request a policy plugin could veto, in a process that cannot ask it. An open
/// policy must not read as no policy.
pub const POLICY_UNASKED: &str = "A policy plugin is enabled and no service answers: this process does not run policy plugins itself, so the request is refused rather than admitted unasked.";
pub const POLICY_UNASKED_HINT: &str =
    "Start pacer serve (the service asks the plugin), or disable the policy plugin.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyMode {
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyPoint {
    Delegate,
    Route,
    Review,
}

impl PolicyPoint {
    pub fn name(self) -> &'static str {
        match self {
            Self::Delegate => "delegate",
            Self::Route => "route",
            Self::Review => "review",
        }
    }
}

/// Why a hook did not give a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterError {
    /// An explicit veto, with the policy's reason.
    Veto(String),
    /// The hook failed, timed out or answered with something unusable.
    Failed(String),
    /// The plugin asked for a change this decision cannot take. Open mode notes it as it notes a
    /// failure; [`PolicyOutcome::amendment_refused`] tells a caller that must not go on.
    Amendment(String),
    /// The plugin cannot be consulted at all (missing, not started, crashed, no service).
    /// Closed mode refuses as `unavailable`, so a queued task waits and retries.
    Unavailable(String),
}

/// The input a hook authorizes, possibly amended. A `review` hook never amends.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyReceipt {
    pub input: Value,
}

pub trait PolicyHook: Send + Sync {
    fn id(&self) -> &str;
    fn mode(&self) -> PolicyMode;
    fn decide(
        &self,
        point: PolicyPoint,
        input: &Value,
        deadline: Instant,
    ) -> Result<PolicyReceipt, AdapterError>;
}

/// What the host knows about policy plugins, read once per decision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicySnapshot {
    pub mode: Option<PolicyMode>,
    /// Ids of the installed policy plugins, in registry order.
    pub installed: Vec<String>,
    /// Granted plugins whose manifest cannot be verified, with the reason.
    pub unavailable: Vec<(String, String)>,
}

impl PolicySnapshot {
    pub fn closed(&self) -> bool {
        self.mode == Some(PolicyMode::Closed)
    }
}

/// What the service knows of one granted plugin, asked once per decision.
pub enum PolicyRole {
    /// A policy plugin and the hook that consults it.
    Hook(Arc<dyn PolicyHook>),
    /// A readable manifest that declares no policy point.
    NotPolicy,
    /// A granted plugin that cannot be verified (a missing folder, a refused or unreadable
    /// manifest: it may have been a policy plugin, so closed mode refuses).
    Unavailable(String),
}

/// The service's side of policy plugins. Registered per home by `pacer serve`.
pub trait PolicyProvider: Send + Sync {
    fn resolve(&self, ctx: &Ctx, id: &str) -> PolicyRole;
}

type Providers = Mutex<HashMap<PathBuf, Arc<dyn PolicyProvider>>>;

fn providers() -> &'static Providers {
    static PROVIDERS: OnceLock<Providers> = OnceLock::new();
    PROVIDERS.get_or_init(Providers::default)
}

/// Removes the provider of a home when the service that set it stops.
pub struct ProviderGuard(PathBuf);

impl Drop for ProviderGuard {
    fn drop(&mut self) {
        providers()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Make `provider` answer for policy plugins of `pacer_home` until the guard drops.
pub fn set_provider(pacer_home: &Path, provider: Arc<dyn PolicyProvider>) -> ProviderGuard {
    let key = pacer_home.to_path_buf();
    providers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key.clone(), provider);
    ProviderGuard(key)
}

pub fn provider(pacer_home: &Path) -> Option<Arc<dyn PolicyProvider>> {
    providers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(pacer_home)
        .cloned()
}

#[derive(Clone, Debug, PartialEq)]
pub enum PolicyRefusal {
    /// Closed mode and a policy that cannot run in this build.
    Unavailable(String),
    /// A veto, or a closed-mode failure.
    NotAllowed { reason: String, plugin: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolicyOutcome {
    pub input: Value,
    pub policies: usize,
    /// Open-mode notes, never errors.
    pub warnings: Vec<String>,
    /// A plugin asked for a change this decision cannot take, and the open gate went on without it.
    pub amendment_refused: bool,
}

#[derive(Clone, Default)]
pub struct PolicyGate {
    pub snapshot: PolicySnapshot,
    pub hooks: Vec<Arc<dyn PolicyHook>>,
}

impl PolicyGate {
    pub fn new(snapshot: PolicySnapshot, hooks: Vec<Arc<dyn PolicyHook>>) -> Self {
        Self { snapshot, hooks }
    }

    /// An installed policy nothing in this process can ask: the gate was made without a plugin
    /// owner. `apply` only notes it in open mode; a caller nobody asks again must refuse.
    pub fn unasked(&self) -> bool {
        self.snapshot
            .installed
            .iter()
            .any(|id| !self.hooks.iter().any(|hook| hook.id() == id))
    }

    /// `applyPolicy`. Runs outside every task lock; the caller re-checks its context after.
    pub fn apply(
        &self,
        point: PolicyPoint,
        input: &Value,
        deadline: Instant,
    ) -> Result<PolicyOutcome, PolicyRefusal> {
        let closed = self.snapshot.closed()
            || self
                .hooks
                .iter()
                .any(|hook| hook.mode() == PolicyMode::Closed);
        let mut warnings = Vec::new();
        for (id, reason) in &self.snapshot.unavailable {
            let reason = format!("Granted plugin {id} cannot be verified ({reason})");
            if closed {
                return Err(PolicyRefusal::NotAllowed {
                    reason,
                    plugin: id.clone(),
                });
            }
            warnings.push(reason);
        }
        let mut current = input.clone();
        let mut policies = 0;
        let mut amendment_refused = false;
        for id in &self.snapshot.installed {
            let Some(hook) = self.hooks.iter().find(|hook| hook.id() == id) else {
                if closed {
                    return Err(PolicyRefusal::Unavailable(POLICY_UNAVAILABLE.into()));
                }
                warnings.push(format!("policy plugin {id} is unavailable in this build"));
                continue;
            };
            policies += 1;
            match hook.decide(point, &current, deadline) {
                Ok(receipt) => {
                    current = if point == PolicyPoint::Review {
                        current
                    } else {
                        receipt.input
                    };
                }
                Err(AdapterError::Veto(reason)) => {
                    return Err(PolicyRefusal::NotAllowed {
                        reason,
                        plugin: id.clone(),
                    });
                }
                Err(AdapterError::Unavailable(why)) if closed => {
                    return Err(PolicyRefusal::Unavailable(format!(
                        "policy plugin {id} is unavailable ({why})"
                    )));
                }
                Err(AdapterError::Unavailable(why)) => warnings.push(format!(
                    "policy plugin {id} is unavailable ({why}); continuing without it (open mode)"
                )),
                Err(AdapterError::Failed(_) | AdapterError::Amendment(_)) if closed => {
                    return Err(PolicyRefusal::NotAllowed {
                        reason: "Policy decision failed".into(),
                        plugin: id.clone(),
                    });
                }
                Err(AdapterError::Failed(why)) => warnings.push(ignored(&why)),
                Err(AdapterError::Amendment(why)) => {
                    amendment_refused = true;
                    warnings.push(ignored(&why));
                }
            }
        }
        Ok(PolicyOutcome {
            input: current,
            policies,
            warnings,
            amendment_refused,
        })
    }
}

fn ignored(why: &str) -> String {
    format!("Policy decision failed and was ignored in open mode ({why})")
}

/// Whether a stored grant may stand for a policy plugin when nobody can ask the plugin (TS
/// `policyUnavailable`): not one recorded as `policy: false`, and never one under a bundled plugin's id,
/// which is no policy whatever its grant says.
pub fn may_be_policy(id: &str, grant: &Value) -> bool {
    grant["policy"] != false && !is_bundled(id)
}

/// The provider-consulting gate for the current strategy: delegation, drain routing and
/// message-turn admission all ask the same plugins through it.
pub fn gate(ctx: &Ctx) -> PolicyGate {
    let strategy = match pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        Ok(strategy) => strategy,
        // No strategy at all has no plugins. One that cannot be read (a save in progress,
        // a bad edit) may hold a closed policy: deny rather than guess "open".
        Err(pacer_config::strategy::StrategyError::Missing(_)) => Value::Null,
        Err(error) => {
            return PolicyGate::new(
                PolicySnapshot {
                    mode: Some(PolicyMode::Closed),
                    installed: vec![],
                    unavailable: vec![("strategy".into(), error.to_string())],
                },
                vec![],
            );
        }
    };
    let plugins = &strategy["plugins"];
    let closed = plugins["policy"]["mode"] == "closed";
    let disabled: Vec<&str> = plugins["disabled"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let provider = provider(&ctx.pacer_home);
    let mut installed: Vec<String> = plugins["installed"]
        .as_object()
        .into_iter()
        .flatten()
        // `policy` is absent on legacy grants: only an explicit `false` opts out (TS
        // `policyUnavailable`), so a grant without the key is a policy this build cannot
        // run. With the plugin owner present the manifest decides, not a flag in a file a
        // person can edit: every enabled grant is asked.
        .filter(|(id, grant)| {
            (may_be_policy(id, grant) || (provider.is_some() && !is_bundled(id)))
                && !disabled.contains(&id.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect();
    installed.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    // Inside `pacer serve` the plugin owner answers for each granted plugin (S2.13). With
    // no owner nothing can run a policy: every grant stays an unavailable policy, which
    // closed mode refuses and open mode notes.
    let mut hooks = Vec::new();
    if let Some(provider) = provider {
        let mut consulted = Vec::new();
        let mut unverified = Vec::new();
        for id in installed {
            match provider.resolve(ctx, &id) {
                PolicyRole::Hook(hook) => {
                    hooks.push(hook);
                    consulted.push(id);
                }
                PolicyRole::NotPolicy => {}
                PolicyRole::Unavailable(why) => unverified.push((id, why)),
            }
        }
        installed = consulted;
        return PolicyGate::new(
            PolicySnapshot {
                mode: Some(mode_of(closed)),
                installed,
                unavailable: unverified,
            },
            hooks,
        );
    }
    PolicyGate::new(
        PolicySnapshot {
            mode: Some(mode_of(closed)),
            installed,
            unavailable: vec![],
        },
        hooks,
    )
}

fn mode_of(closed: bool) -> PolicyMode {
    if closed {
        PolicyMode::Closed
    } else {
        PolicyMode::Open
    }
}

#[cfg(test)]
mod grant_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// With no service nobody can be asked: a grant that may be a policy closes a closed policy, and one
    /// for a bundled plugin does not.
    #[test]
    fn with_no_service_a_bundled_grant_is_no_policy() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            home.path().into(),
            home.path().into(),
            Default::default(),
            1.0,
        );
        let snapshot = |grants: &str| {
            let text = format!(
                "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\nplugins:\n  policy: {{mode: closed}}\n  installed:\n{grants}"
            );
            std::fs::write(home.path().join("strategy.yaml"), text).unwrap();
            gate(&ctx).snapshot.installed
        };
        let grant = |id: &str, policy: &str| {
            format!("    {id}: {{version: 1.0.0, capabilities: [log]{policy}}}\n")
        };
        let bundled = grant("pacer-notify", "") + &grant("pacer-endpoints", ", policy: true");
        assert_eq!(snapshot(&bundled), Vec::<String>::new());
        for policy in ["", ", policy: true"] {
            let real = bundled.clone() + &grant("fx-policy", policy);
            assert_eq!(snapshot(&real), ["fx-policy"], "{policy}");
        }
        let off = grant("fx-policy", ", policy: false");
        assert_eq!(snapshot(&off), Vec::<String>::new());
    }
}
