//! The pairing hand-over. Pair is offered to each enabled plugin that contributes `pairing`
//! (`pairing.start`, 10 s in all); the core never pairs itself. With the core on, the plugin
//! registry still lives in the TypeScript core and [`CorePairing`] asks it over Core's private
//! plugin channel. With the core off, [`NativePairing`] asks the serving plugin host of this
//! process (`pacer-plugin-registry`) the same way, so Pair works without a core.
use super::extension_calls::DoorCalls;
use crate::core_link::CoreLink;
use pacer_discovery_ops::handover::{Handover, HandoverFuture, PairTarget, PairingHandler};
use pacer_foundation::Ctx;
use pacer_plugin_host::{BrokerError, PairingCandidate, PairingRegistry, handover_pairing};
use pacer_plugin_ops::extension::{ExtensionCalls, find_all};
use pacer_plugin_registry::{CallError, Host, serving_host};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

type Calls = Box<dyn ExtensionCalls>;

pub struct CorePairing {
    ctx: Ctx,
    /// A fresh registry link per hand-over, so concurrent ones never share a response queue.
    calls: Box<dyn Fn() -> Calls + Send + Sync>,
}

impl CorePairing {
    pub fn new(ctx: Ctx, core: Arc<dyn CoreLink>) -> Self {
        Self::with_calls(ctx, move || Box::new(DoorCalls::from_link(core.clone())))
    }

    pub(crate) fn with_calls(ctx: Ctx, calls: impl Fn() -> Calls + Send + Sync + 'static) -> Self {
        Self {
            ctx,
            calls: Box::new(calls),
        }
    }
}

/// The handler a service installs: the core's registry when a core runs, the native plugin host
/// when it does not (never none, so Pair answers instead of being `unavailable`).
pub fn installed(
    core_off: bool,
    make: impl FnOnce() -> CorePairing,
) -> Option<Arc<dyn PairingHandler>> {
    let core = make();
    Some(if core_off {
        Arc::new(NativePairing::new(core.ctx)) as Arc<dyn PairingHandler>
    } else {
        Arc::new(core)
    })
}

/// Pair offered to the enabled, granted plugins of this process's own plugin host (the serving
/// host of `pacer-plugin-registry`), with no core. The host is looked up at each hand-over, so
/// the order in which the service starts its parts does not matter; with no serving host no
/// plugin is asked and nothing is handed over.
pub struct NativePairing {
    ctx: Ctx,
}

impl NativePairing {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }
}

/// What the hand-over asks of the host. A plugin's own words never reach a log line: errors are
/// named by kind only, so nothing a pairing plugin was told or answered is ever written.
struct HostRegistry {
    host: Arc<Host>,
    ctx: Ctx,
}

fn kind(error: &CallError) -> &'static str {
    match error {
        CallError::Unknown(_) => "plugin is unknown",
        CallError::Refused(_) => "plugin is refused",
        CallError::Unavailable(_) => "plugin is unavailable",
        CallError::Timeout(_) => "plugin did not answer in time",
    }
}

impl PairingRegistry for HostRegistry {
    async fn start(
        &mut self,
        id: &str,
        params: Value,
        budget: Duration,
    ) -> Result<Value, BrokerError> {
        self.host
            .call(&self.ctx, id, "pairing.start", params, budget)
            .await
            .map_err(|error| BrokerError::Effect(kind(&error).to_owned()))
    }

    fn log(&mut self, id: &str, message: &str) {
        self.host.log_line(id, message);
    }
}

impl PairingHandler for NativePairing {
    fn hand_over(&self, target: PairTarget, budget: Duration) -> HandoverFuture<'_> {
        Box::pin(async move {
            let none = Handover {
                handed_over: false,
                plugin: None,
            };
            let Some(host) = serving_host() else {
                return none;
            };
            let Ok(entries) = host.snapshot(&self.ctx) else {
                return none;
            };
            // Enabled (`idle`, `starting`, `ready`) and contributing `pairing`. A plugin that is
            // disabled or waits for a grant is not in that set, and the host refuses it again.
            let candidates: Vec<PairingCandidate> = find_all(&entries, "pairing", |_| true)
                .into_iter()
                .map(|id| PairingCandidate {
                    id,
                    enabled: true,
                    pairing: true,
                })
                .collect();
            let seen = json!({"discoveryId": target.discovery_id, "name": target.name, "hints": target.hints});
            let mut registry = HostRegistry {
                host,
                ctx: self.ctx.clone(),
            };
            let result = handover_pairing(&candidates, seen, &mut registry, budget).await;
            Handover {
                handed_over: result["handedOver"] == true,
                plugin: result["plugin"].as_str().map(str::to_owned),
            }
        })
    }
}

struct CoreRegistry {
    ctx: Ctx,
    calls: Calls,
}

impl PairingRegistry for CoreRegistry {
    async fn start(
        &mut self,
        id: &str,
        params: Value,
        _budget: Duration,
    ) -> Result<Value, BrokerError> {
        self.calls
            .call(&self.ctx, id, "pairing.start", params)
            .await
            .map_err(|error| BrokerError::Effect(error.message))
    }

    fn log(&mut self, id: &str, message: &str) {
        eprintln!("pacer: pairing plugin {id}: {message}");
    }
}

impl PairingHandler for CorePairing {
    fn hand_over(&self, target: PairTarget, budget: Duration) -> HandoverFuture<'_> {
        Box::pin(async move {
            let none = Handover {
                handed_over: false,
                plugin: None,
            };
            let mut calls = (self.calls)();
            let Ok(entries) = calls.entries(&self.ctx).await else {
                return none;
            };
            let candidates: Vec<PairingCandidate> = find_all(&entries, "pairing", |_| true)
                .into_iter()
                .map(|id| PairingCandidate {
                    id,
                    enabled: true,
                    pairing: true,
                })
                .collect();
            let seen = json!({"discoveryId": target.discovery_id, "name": target.name, "hints": target.hints});
            let mut registry = CoreRegistry {
                ctx: self.ctx.clone(),
                calls,
            };
            let result = handover_pairing(&candidates, seen, &mut registry, budget).await;
            Handover {
                handed_over: result["handedOver"] == true,
                plugin: result["plugin"].as_str().map(str::to_owned),
            }
        })
    }
}

#[cfg(test)]
mod tests;
