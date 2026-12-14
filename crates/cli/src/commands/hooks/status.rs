use pacer_foundation::{Ctx, fsutil::write_json_atomic};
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

fn capture_target(ctx: &Ctx, strategy: Option<&Value>) -> (Option<Value>, bool) {
    let Some(dir) = ctx.env.get("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) else {
        return (None, false);
    };
    if resolve(dir) == resolve(ctx.home.join(".claude")) {
        return (None, false);
    }
    let account = strategy
        .and_then(|s| s["accounts"].as_object())
        .into_iter()
        .flat_map(|a| a.values())
        .find(|a| {
            a["kind"] == "claude"
                && a["source"] != "default"
                && folder(ctx, a).is_some_and(|p| resolve(p) == resolve(dir))
        })
        .cloned();
    let warning = account.is_none();
    (account, warning)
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
        let matched = accounts.iter().find(|a| {
            if custom {
                a["source"] != "default"
                    && folder(ctx, a).is_some_and(|p| Some(resolve(p)) == configured.map(resolve))
            } else {
                a["source"] == "default"
            }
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
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    let (account, warning) = capture_target(ctx, strategy.as_ref());
    if let Some(input) = super::input(input)
        && input["rate_limits"].is_object()
        && input["rate_limits"]["seven_day"].is_object()
    {
        let mut limits = input["rate_limits"].clone();
        limits["captured_at"] = json!(ctx.now);
        if warning {
            limits["warning"] =
                json!("unknown CLAUDE_CONFIG_DIR; using the default Claude account");
        }
        let _ = write_json_atomic(&folders::claude_cache_file(ctx, account.as_ref()), &limits);
    }
    // A torn cache is an empty status line, as required by the hook cutover contract.
    for path in [
        folders::claude_cache_file(ctx, account.as_ref()),
        ctx.pacer_home.join("link/latest.json"),
    ] {
        if let Ok(bytes) = std::fs::read(path)
            && serde_json::from_slice::<Value>(&bytes).is_err()
        {
            return String::new();
        }
    }
    match status(ctx, None) {
        Ok(st) => {
            let line = crate::status_line::render(Some(&st), 80, true);
            if warning {
                format!(
                    "{line}\nWarning: unknown CLAUDE_CONFIG_DIR; using the default Claude account"
                )
            } else {
                line
            }
        }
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
    use pacer_foundation::fsutil::read_json;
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
        let cache: Value = read_json(&folders::claude_cache_file(&ctx, None)).unwrap();
        assert_eq!(cache["captured_at"], 42.0);
        assert_eq!(cache["seven_day"]["used_percentage"], 23);
    }
}
