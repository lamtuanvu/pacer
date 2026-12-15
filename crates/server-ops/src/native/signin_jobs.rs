//! Core-off `account.signin` (S2.8). Without a terminal-open op (S5) the reply is the headless
//! command text. TypeScript polled usage every 15 s for ten minutes while a login completed
//! (decision D5, dropped): this refreshes the account's usage once after a delay, through the
//! service's status runtime, so the usage store and the sign-in state it feeds stay in one place.
//! When a terminal-open op exists it adds one more refresh at terminal exit.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_foundation::{Ctx, api::OpFuture};
use pacer_status::usage::UsageReads;
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex, time::Duration};

/// How long after the reply the one delayed refresh runs: time to sign in at a terminal.
const REFRESH_DELAY: Duration = Duration::from_secs(120);

/// The sleeping task of each account folder, so a repeated sign-in replaces it rather than
/// stacking (`signinPolls` in TypeScript). Only the sleep is ever aborted: once the delay has
/// passed the refresh runs in its own task, which nothing cancels.
static PENDING: Mutex<Option<HashMap<String, (tokio::task::Id, tokio::task::AbortHandle)>>> =
    Mutex::new(None);

fn delay(ctx: &Ctx) -> Duration {
    #[cfg(feature = "test-seams")]
    if let Some(ms) = ctx
        .env
        .get("PACER_TEST_SIGNIN_REFRESH_MS")
        .and_then(|v| v.parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    #[cfg(not(feature = "test-seams"))]
    let _ = ctx;
    REFRESH_DELAY
}

fn schedule_refresh(ctx: &Ctx, account: String) {
    // With no service (the CLI's in-process registry) the process exits before the delay ends.
    if !super::usage_jobs::serving() {
        return;
    }
    let Ok(status) = super::usage_jobs::status() else {
        return;
    };
    let wait = delay(ctx);
    let ctx = ctx.clone();
    let key = format!("{}:{account}", ctx.pacer_home.display());
    // Hold the lock across the spawn so the task cannot look itself up before it is registered.
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let task = tokio::spawn({
        let key = key.clone();
        async move {
            tokio::time::sleep(wait).await;
            let me = tokio::task::id();
            if let Some(map) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                && map.get(&key).is_some_and(|(id, _)| *id == me)
            {
                map.remove(&key);
            }
            // Detached: a later sign-in must not cancel a refresh that has started.
            tokio::spawn(async move {
                // A usage or configuration failure is the next refresh's to retry.
                let outcome = status
                    .usage
                    .refresh_account_usage(&ctx.at_now(), &account, false)
                    .await
                    .map_or_else(
                        |_| "failed".to_owned(),
                        |r| r["outcome"].as_str().unwrap_or("unchanged").to_owned(),
                    );
                eprintln!("pacer: account.signin: usage refresh of {account}: {outcome}");
            });
        }
    });
    if let Some((_, old)) = pending
        .get_or_insert_with(HashMap::new)
        .insert(key, (task.id(), task.abort_handle()))
    {
        old.abort();
    }
}

/// `account.signin`: with the core running the TypeScript service opens the terminal and polls;
/// this answers its refusals only.
pub(crate) fn account_signin(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    if !pacer_foundation::core_off::is_off() {
        return pacer_account_ops::account_list_ops::account_signin_stub(ctx, params);
    }
    Box::pin(async move {
        let plan = pacer_account_ops::account_list_ops::account_signin_plan(ctx, &params)?;
        schedule_refresh(ctx, plan.account);
        Ok(plan.reply)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_process_with_no_service_schedules_no_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().join(".pacer"),
            HashMap::new(),
            1_700_000_000.0,
        );
        assert!(!super::super::usage_jobs::serving());
        schedule_refresh(&ctx, "acct".into());
        let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        assert!(pending.as_ref().is_none_or(HashMap::is_empty));
    }
}
