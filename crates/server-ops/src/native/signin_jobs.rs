//! Core-off `account.signin` (S2.8, S5.5). The login opens in a terminal; on a headless host the
//! reply is the command text. TypeScript polled usage every 15 s for ten minutes while a login completed
//! (decision D5, dropped): this refreshes the account's usage once after a delay, through the
//! service's status runtime, so the usage store and the sign-in state it feeds stay in one place.
//! A login in the built-in terminal adds one more refresh when that terminal exits.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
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

/// One usage refresh of `account`, through the service's status runtime (detached: a later
/// sign-in must not cancel a refresh that has started).
fn refresh_now(
    ctx: &Ctx,
    status: std::sync::Arc<pacer_status::compute::StatusRuntime>,
    account: String,
) {
    let ctx = ctx.clone();
    tokio::spawn(pacer_foundation::blocking::may_block(async move {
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
    }));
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
            refresh_now(&ctx, status, account);
        }
    });
    if let Some((_, old)) = pending
        .get_or_insert_with(HashMap::new)
        .insert(key, (task.id(), task.abort_handle()))
    {
        old.abort();
    }
}

/// How often the exit watch looks at the terminal, and how long it keeps looking.
const EXIT_POLL: Duration = Duration::from_millis(500);
const EXIT_WATCH: Duration = Duration::from_secs(12 * 60 * 60);

/// Refreshes the account's usage once when the built-in terminal that ran its login ends (the
/// person finished or closed it), the exit-time counterpart of the delayed refresh.
fn refresh_at_terminal_exit(ctx: &Ctx, account: String, terminal: String) {
    if !super::usage_jobs::serving() {
        return;
    }
    let Ok(status) = super::usage_jobs::status() else {
        return;
    };
    let ctx = ctx.clone();
    tokio::spawn(pacer_foundation::blocking::may_block(async move {
        let started = std::time::Instant::now();
        loop {
            // A terminal that is gone or no longer live has exited.
            let live = pacer_session_ops::terminals::presentation(&ctx, &terminal)
                .is_ok_and(|t| t["live"] == true);
            if !live {
                break;
            }
            if started.elapsed() > EXIT_WATCH {
                return;
            }
            tokio::time::sleep(EXIT_POLL).await;
        }
        refresh_now(&ctx, status, account);
    }));
}

/// `account.signin`: with the core running the TypeScript service opens the terminal and polls;
/// this answers its refusals only. With the core off the login (or an interactive flow) opens
/// natively: in the built-in terminal for the app's own requests, else in the configured
/// terminal app or tmux, else the command text comes back for a person to run.
pub(crate) fn account_signin(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    if !pacer_foundation::core_off::is_off() {
        return pacer_account_ops::account_list_ops::account_signin_stub(ctx, params);
    }
    Box::pin(async move {
        let plan = pacer_account_ops::account_list_ops::account_signin_plan(ctx, &params)?;
        let Some(open) = plan.open else {
            if let Some(account) = plan.account {
                schedule_refresh(ctx, account);
            }
            return Ok(plan.reply);
        };
        let opened = open_login(ctx, open).await?;
        if let Some(account) = plan.account {
            schedule_refresh(ctx, account.clone());
            if let Some(terminal) = opened["terminalId"].as_str() {
                refresh_at_terminal_exit(ctx, account, terminal.to_owned());
            }
        }
        Ok(opened)
    })
}

/// Whether the HTTP front door authenticated the request as the app (cookie), whose terminal
/// actions always run in the built-in terminal.
fn from_app(ctx: &Ctx) -> bool {
    ctx.env
        .get(pacer_messaging_ops::msg_ops::CALLER_AUTH_ENV)
        .is_some_and(|v| v == "app")
}

async fn open_login(
    ctx: &Ctx,
    open: pacer_account_ops::account_list_ops::SigninOpen,
) -> Result<Value, CoreError> {
    use pacer_account_ops::account_list_ops::SigninTarget;
    use pacer_session_ops::opener::{OpenTarget, TerminalRequest, open_terminal};
    let mut argv = Vec::new();
    if open.pacer_prefix {
        argv = pacer_agent_connect::ops::pacer_argv(ctx)?;
    }
    argv.extend(open.argv);
    let target = if from_app(ctx) {
        OpenTarget::Builtin
    } else {
        match open.target {
            SigninTarget::Auto => OpenTarget::Auto,
            SigninTarget::Terminal => OpenTarget::Terminal,
            SigninTarget::Tmux => OpenTarget::Tmux,
        }
    };
    let opened = open_terminal(
        ctx,
        TerminalRequest {
            argv,
            env: open.env,
            title: open.title,
            target,
            worktree: open.worktree.map(Into::into),
            request_id: open.request_id,
        },
    )
    .await?;
    serde_json::to_value(opened).map_err(|e| CoreError::new(Code::Internal, e.to_string()))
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
