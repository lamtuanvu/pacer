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

/// The pending refresh of each account folder, so a repeated sign-in replaces it rather than
/// stacking (`signinPolls` in TypeScript).
static PENDING: Mutex<Option<HashMap<String, tokio::task::AbortHandle>>> = Mutex::new(None);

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
    let Ok(status) = super::usage_jobs::status() else {
        return;
    };
    let wait = delay(ctx);
    let ctx = ctx.clone();
    let key = format!("{}:{account}", ctx.pacer_home.display());
    let task = tokio::spawn({
        let key = key.clone();
        async move {
            tokio::time::sleep(wait).await;
            // A usage or configuration failure is the next refresh's to retry; nobody waits on this.
            let outcome = status
                .usage
                .refresh_account_usage(&ctx.at_now(), &account, false)
                .await
                .map_or_else(
                    |_| "failed".to_owned(),
                    |r| r["outcome"].as_str().unwrap_or("unchanged").to_owned(),
                );
            eprintln!("pacer: account.signin: usage refresh of {account}: {outcome}");
            if let Some(map) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                map.remove(&key);
            }
        }
    });
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = pending
        .get_or_insert_with(HashMap::new)
        .insert(key, task.abort_handle())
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
