use pacer_foundation::Ctx;
use pacer_status::{
    activity::ActivityRebuilds,
    compute::{StatusOptions, StatusRuntime, compute_status},
    folders,
    login_path::LoginPaths,
    readers::BuiltinDoor,
    usage::NativeUsage,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) fn folder(ctx: &Ctx, account: &Value) -> Option<PathBuf> {
    if account["source"] == "orca" {
        return folders::orca_account_home(
            ctx,
            account["kind"].as_str()?,
            account["orcaAccount"].as_str().unwrap_or(""),
        );
    }
    let home = account["home"].as_str()?;
    Some(if home == "~" {
        ctx.home.clone()
    } else if let Some(rest) = home.strip_prefix("~/") {
        ctx.home.join(rest)
    } else {
        resolve(home)
    })
}

pub(super) fn resolve(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            _ => out.push(c),
        }
    }
    out
}

/// `accountOnSessionLogin` (`src/install/role.ts`): a Claude Code session in a folder no account
/// lists is still the account signed in to the same login.
fn account_on_session_login<'a>(ctx: &Ctx, accounts: &[&'a Value]) -> Option<&'a Value> {
    let session = pacer_usage_ledger::claude_session_owner(ctx);
    if session.kind != "login" {
        return None;
    }
    accounts.iter().copied().find(|a| {
        pacer_usage_ledger::claude_account_owner(ctx, a)
            .is_some_and(|own| own.kind == "login" && own.id == session.id)
    })
}

/// `captureClaudeRateLimits` (`src/install/statusline.ts`): save the limits Claude Code handed to
/// this status line under whoever is signed in to the session's folder. A session whose owner no
/// configured account shares still writes its own ledger file; it is never filed under another
/// account.
fn capture_claude_rate_limits(ctx: &Ctx, input: &Value) -> bool {
    let Some(limits) = input["rate_limits"]
        .as_object()
        .filter(|l| l.get("seven_day").is_some_and(Value::is_object))
    else {
        return false;
    };
    let windows = pacer_usage_ledger::claude_windows(limits);
    if windows.is_empty() {
        return false;
    }
    let entry = json!({"capturedAt": ctx.now, "source": "status-line", "windows": windows});
    pacer_usage_ledger::write_ledger(
        ctx,
        false,
        pacer_usage_ledger::LedgerAgent::Claude,
        &pacer_usage_ledger::claude_session_owner(ctx),
        &entry,
        false,
    )
    .filed()
}

pub(super) fn status(ctx: &Ctx, agent: Option<&str>) -> Result<Value, String> {
    #[cfg(feature = "test-seams")]
    if let Some(delay) = ctx
        .env
        .get("PACER_TEST_HOOK_STATUS_DELAY_MS")
        .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(delay.min(12000)));
    }
    let mut strategy =
        pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(|e| e.to_string())?;
    let agent = agent
        .or_else(|| strategy["planner"]["agent"].as_str())
        .unwrap_or("")
        .to_owned();
    let variable = match agent.as_str() {
        "claude-code" => Some(("CLAUDE_CONFIG_DIR", ".claude", "claude")),
        "codex" => Some(("CODEX_HOME", ".codex", "codex")),
        _ => None,
    };
    let mut warning = false;
    if let Some((var, default, kind)) = variable {
        let configured = ctx.env.get(var).filter(|v| !v.is_empty());
        let custom = configured.is_some_and(|p| resolve(p) != resolve(ctx.home.join(default)));
        let accounts: Vec<Value> = strategy["accounts"]
            .as_object()
            .into_iter()
            .flat_map(|a| a.values())
            .filter(|a| a["kind"] == kind)
            .cloned()
            .collect();
        let by_folder = accounts.iter().find(|a| {
            if custom {
                a["source"] != "default"
                    && folder(ctx, a).is_some_and(|p| Some(resolve(p)) == configured.map(resolve))
            } else {
                a["source"] == "default"
            }
        });
        // A Claude Code session in a folder no account lists is still the account signed in to the same login.
        let matched = by_folder.or_else(|| {
            (kind == "claude" && configured.is_some())
                .then(|| account_on_session_login(ctx, &accounts.iter().collect::<Vec<_>>()))
                .flatten()
        });
        warning = custom && matched.is_none();
        let selected = matched.or_else(|| accounts.iter().find(|a| a["source"] == "default"));
        let name = selected.and_then(|a| a["name"].as_str()).unwrap_or("");
        strategy["planner"] = json!({"agent": agent, "account": name});
        if let Some(account) = selected {
            let id = if account["source"] == "default" {
                agent.clone()
            } else {
                format!("{agent}#{name}")
            };
            if strategy["runners"].get(&id).is_none() {
                strategy["runners"][&id] = json!({"id": id, "name": id, "agent": agent, "account": name, "host": null, "model": account["model"]});
            }
        }
    }
    pacer_status::compute::set_provider_exclusions(|strategy, rows| {
        pacer_routing::support::mark_unsupported(strategy, rows, &pacer_routing::support::LocalHost)
    });
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let door = BuiltinDoor::new();
    let runtime = StatusRuntime {
        usage: NativeUsage::new(door.clone()),
        door,
        login: LoginPaths::new(),
        activity: ActivityRebuilds::with_trigger(background_activity),
    };
    // Use the ordinary loader: it validates the cache and builds cold profiles.
    let opts = StatusOptions::default();
    let mut status = rt
        .block_on(compute_status(ctx, &strategy, &opts, &runtime))
        .map_err(|e| e.to_string())?;
    if warning {
        let warnings = status
            .as_object_mut()
            .ok_or("invalid status")?
            .entry("warnings")
            .or_insert(json!([]));
        if let Some(w) = warnings.as_array_mut() {
            w.push(json!("planner session runs on an unknown config folder"));
        }
    }
    Ok(status)
}

pub(super) fn statusline(ctx: &Ctx, input: &str) -> String {
    if let Some(input) = super::input(input) {
        let _ = capture_claude_rate_limits(ctx, &input);
    }
    // A torn link snapshot is an empty status line, as required by the hook cutover contract.
    if let Ok(bytes) = std::fs::read(ctx.pacer_home.join("link/latest.json"))
        && serde_json::from_slice::<Value>(&bytes).is_err()
    {
        return String::new();
    }
    match status(ctx, None) {
        Ok(st) => crate::status_line::render(Some(&st), 80, true),
        Err(_) => String::new(),
    }
}

// The hook returns the stale profile immediately. Only the native worker owns
// the rescan: an in-process thread would die at the CLI's process::exit.
fn background_activity(ctx: Ctx) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let lock = pacer_foundation::fsutil::read_json::<Value>(&ctx.pacer_home.join("activity.lock"));
    let Some(lock) = lock.filter(|v| v["pid"].as_u64() == Some(std::process::id() as u64)) else {
        return;
    };
    let Some(token) = lock["token"].as_str().filter(|v| !v.is_empty()) else {
        return;
    };
    let spawned = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg("_activity")
            .env_clear()
            .envs(&ctx.env)
            .env("HOME", &ctx.home)
            .env("PACER_HOME", &ctx.pacer_home)
            .env("PACER_ACTIVITY_LOCK_TOKEN", token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    });
    if spawned.is_err() {
        pacer_status::activity::release_activity_lock(&ctx);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn corrupt_strategy_is_silent_but_capture_survives() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            temp.path().join("home"),
            temp.path().join("pacer"),
            Default::default(),
            42.0,
        );
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), "{bad").unwrap();
        assert_eq!(
            statusline(
                &ctx,
                r#"{"rate_limits":{"seven_day":{"used_percentage":23}}}"#
            ),
            ""
        );
        let owner = pacer_usage_ledger::claude_session_owner(&ctx);
        let reading = pacer_usage_ledger::read_ledger(
            &ctx,
            pacer_usage_ledger::LedgerAgent::Claude,
            &owner.id,
        )
        .unwrap();
        assert_eq!(reading.captured_at, 42.0);
        assert_eq!(reading.source, "status-line");
        assert_eq!(reading.windows[0].used_pct, Some(23.0));
    }
}
