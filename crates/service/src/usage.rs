//! Automatic usage refresh loop.
//!
//! First tick after 3 s, then every 15 minutes. One refresh per configured
//! account, with the TypeScript `automaticAt` rule: an automatic refresh within
//! 15 minutes of the previous one is reported `unchanged` and performs no read.
//! The reference read stays in Core (`refreshAccountUsage`) through the private
//! loop-effects bridge until B8 lands the full native `limits.refresh`.

use crate::{CoreEffects, Ctx, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use pacer_config::strategy::load_strategy;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

/// The per-account automatic refresh throttle, as `AUTOMATIC_INTERVAL_S` in
/// `src/usage/refresh.ts`.
pub const AUTOMATIC_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// Outcome of one account's refresh, mirroring `UsageRefreshResult["outcome"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshOutcome {
    Updated,
    Unchanged,
    Unsupported,
    Failed,
}

impl RefreshOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Unsupported => "unsupported",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "updated" => Some(Self::Updated),
            "unchanged" => Some(Self::Unchanged),
            "unsupported" => Some(Self::Unsupported),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

impl std::fmt::Display for RefreshOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One account's result, kept as a small value so tests can assert the
/// `unchanged` throttle without inspecting the effect traffic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshResult {
    pub account: String,
    pub outcome: RefreshOutcome,
}

/// The refresh source. Tests supply a recorder; production asks Core to run
/// `refreshAccountUsage` for one account.
pub trait UsageRefresher: Send + Sync + 'static {
    /// Configured account names, in the strategy's key order (`Object.keys`).
    fn accounts(&self, ctx: &Ctx) -> Result<Vec<String>, LoopError>;

    fn refresh<'a>(
        &'a self,
        ctx: &'a Ctx,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RefreshResult, LoopError>> + Send + 'a>>;
}

/// Production refresher: the body is Core's `refreshAccountUsage(ctx, name)`.
pub struct CoreUsageRefresher {
    pub effects: Arc<dyn CoreEffects>,
}

impl UsageRefresher for CoreUsageRefresher {
    fn accounts(&self, ctx: &Ctx) -> Result<Vec<String>, LoopError> {
        let strategy =
            load_strategy(&ctx.pacer_home).map_err(|error| LoopError::other(error.to_string()))?;
        Ok(strategy
            .get("accounts")
            .and_then(Value::as_object)
            .map(|accounts| accounts.keys().cloned().collect())
            .unwrap_or_default())
    }

    fn refresh<'a>(
        &'a self,
        _ctx: &'a Ctx,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RefreshResult, LoopError>> + Send + 'a>> {
        let account = account.to_owned();
        Box::pin(async move {
            let reply = self
                .effects
                .call(json!({ "kind": "usage.refresh", "account": account }))
                .await?;
            let outcome = reply
                .get("outcome")
                .and_then(Value::as_str)
                .and_then(RefreshOutcome::parse)
                .ok_or_else(|| LoopError::other("invalid usage refresh reply"))?;
            Ok(RefreshResult { account, outcome })
        })
    }
}

/// The 15-minute automatic usage loop.
pub struct Usage {
    refresher: Arc<dyn UsageRefresher>,
    automatic_at: Mutex<HashMap<String, f64>>,
    last_results: Mutex<Vec<RefreshResult>>,
}

impl Usage {
    pub fn new(refresher: Arc<dyn UsageRefresher>) -> Self {
        Self {
            refresher,
            automatic_at: Mutex::new(HashMap::new()),
            last_results: Mutex::new(Vec::new()),
        }
    }

    /// The last pass's per-account outcomes, for diagnostics and tests.
    pub fn last_results(&self) -> Vec<RefreshResult> {
        #[allow(clippy::unwrap_used)]
        self.last_results.lock().unwrap().clone()
    }

    /// One pass. Accounts refreshed less than 15 minutes ago report
    /// `unchanged` without calling the refresher at all.
    pub async fn refresh_all(
        &self,
        ctx: &Ctx,
        stop: &StopFlag,
    ) -> Result<Vec<RefreshResult>, LoopError> {
        let accounts = self.refresher.accounts(ctx)?;
        let mut results = Vec::with_capacity(accounts.len());
        for account in accounts {
            if stop.stopped() {
                break;
            }
            let now = ctx.now;
            let due = {
                #[allow(clippy::unwrap_used)]
                let automatic_at = self.automatic_at.lock().unwrap();
                match automatic_at.get(&account) {
                    Some(at) => now - *at >= AUTOMATIC_INTERVAL.as_secs_f64(),
                    None => true,
                }
            };
            let result = if due {
                let result = self.refresher.refresh(ctx, &account).await?;
                #[allow(clippy::unwrap_used)]
                self.automatic_at
                    .lock()
                    .unwrap()
                    .insert(account.clone(), now);
                result
            } else {
                RefreshResult {
                    account,
                    outcome: RefreshOutcome::Unchanged,
                }
            };
            results.push(result);
        }
        #[allow(clippy::unwrap_used)]
        let mut last_results = self.last_results.lock().unwrap();
        *last_results = results.clone();
        Ok(results)
    }
}

impl ServiceLoop for Usage {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Usage,
            first_delay: Duration::from_secs(3),
            every: AUTOMATIC_INTERVAL,
            jitter: Duration::ZERO,
        }
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        Box::pin(async move {
            for result in self.refresh_all(ctx, stop).await? {
                if result.outcome == RefreshOutcome::Failed {
                    eprintln!("pacer: service usage refresh failed for {}", result.account);
                }
            }
            Ok(())
        })
    }
}
