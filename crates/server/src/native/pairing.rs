//! The pairing hand-over while the plugin registry still lives in the TypeScript core: Pair is
//! offered to each enabled plugin that contributes `pairing` over Core's private plugin channel
//! (`pairing.start`, 10 s in all). The core never pairs itself. The S2 plugin owner replaces this
//! handler with a native one; with no core running, nothing is installed and Pair is `unavailable`.
use super::extension_calls::DoorCalls;
use crate::serve::core_child::CoreChild;
use pacer_discovery_ops::handover::{Handover, HandoverFuture, PairTarget, PairingHandler};
use pacer_foundation::Ctx;
use pacer_plugin_host::{BrokerError, PairingCandidate, PairingRegistry, handover_pairing};
use pacer_plugin_ops::extension::{ExtensionCalls, find_all};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(crate) struct CorePairing {
    ctx: Ctx,
    core: Arc<CoreChild>,
}

impl CorePairing {
    pub(crate) fn new(ctx: Ctx, core: Arc<CoreChild>) -> Self {
        Self { ctx, core }
    }
}

struct CoreRegistry {
    ctx: Ctx,
    calls: DoorCalls,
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
            let mut calls = DoorCalls::http(self.core.clone());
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
