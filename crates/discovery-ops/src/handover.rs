//! Pair: the hand-over of a found machine to the first plugin that contributes `pairing`
//! (`src/discovery/handover.ts`). The core never pairs itself. The service installs a
//! [`PairingHandler`] (`pacer serve` always does: the native plugin host core-off, the core's
//! registry core-on); with no pairing plugin it answers `handedOver: false` and the prompt stays open.
//! Only a process with no handler at all (a library caller) answers `unavailable` with a hint.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use crate::discovery_ops::update_state;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    ctx::unix_now,
};
use serde_json::{Map, Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, RwLock},
    time::Duration,
};

/// The whole hand-over finishes within this, below the CLI client's 15 s request timeout.
pub const HANDOVER_BUDGET: Duration = Duration::from_secs(10);

/// What a plugin is told about the machine. All three are sanitized (SEC-16) and are never used
/// to build URLs or commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairTarget {
    pub discovery_id: String,
    pub name: String,
    pub hints: String,
}

/// The outcome of offering a machine to the pairing plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handover {
    pub handed_over: bool,
    pub plugin: Option<String>,
}

pub type HandoverFuture<'a> = Pin<Box<dyn Future<Output = Handover> + Send + 'a>>;

/// Tries each enabled plugin that contributes `pairing` in turn, within one time budget, and
/// reports whether one accepted. A failing plugin counts as not accepting; it never fails Pair.
pub trait PairingHandler: Send + Sync {
    fn hand_over(&self, target: PairTarget, budget: Duration) -> HandoverFuture<'_>;
}

static HANDLER: RwLock<Option<Arc<dyn PairingHandler>>> = RwLock::new(None);

/// Installs (or removes) the process-wide handler. Called by the plugin owner when it is ready.
pub fn set_pairing_handler(handler: Option<Arc<dyn PairingHandler>>) {
    if let Ok(mut slot) = HANDLER.write() {
        *slot = handler;
    }
}

pub fn pairing_handler() -> Option<Arc<dyn PairingHandler>> {
    HANDLER.read().ok().and_then(|slot| slot.clone())
}

fn text(seen: &Map<String, Value>, key: &str) -> String {
    seen.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Hands the machine over and, when a plugin accepted, records `handedOverAt` so the prompt
/// closes everywhere. Without a handler: `unavailable`, and nothing is written.
pub(crate) async fn pair(
    ctx: &Ctx,
    id: &str,
    seen: &Map<String, Value>,
    handler: Option<Arc<dyn PairingHandler>>,
) -> Result<Value, CoreError> {
    let Some(handler) = handler else {
        return Err(CoreError::new(
            Code::Unavailable,
            "No plugin that provides pairing is installed.",
        )
        .hint("Pairing is provided by plugins. Install one, then try Pair again."));
    };
    let target = PairTarget {
        discovery_id: id.to_owned(),
        name: text(seen, "name"),
        hints: text(seen, "hints"),
    };
    let result = tokio::time::timeout(HANDOVER_BUDGET, handler.hand_over(target, HANDOVER_BUDGET))
        .await
        .unwrap_or(Handover {
            handed_over: false,
            plugin: None,
        });
    if !result.handed_over {
        return Ok(json!({"handedOver": false}));
    }
    let at = unix_now().floor() as i64;
    update_state(ctx, None, false, |s| {
        if let Some(Value::Object(x)) = s
            .doc
            .get_mut("seen")
            .and_then(Value::as_object_mut)
            .and_then(|seen| seen.get_mut(id))
        {
            x.insert("handedOverAt".into(), json!(at));
        }
        Ok(())
    })?;
    let mut out = json!({"handedOver": true});
    if let Some(plugin) = result.plugin {
        out["plugin"] = json!(plugin);
    }
    Ok(out)
}
