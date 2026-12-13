//! `src/setup/check.ts`: cheap configuration facts and cache-only native status.
use pacer_agent_connect::{fsx::sha256_hex, record::FileChange, undo::pieces_present};
use pacer_config::strategy::load_strategy;
use pacer_doctor::{DoctorEnv, manifest};
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
};
use pacer_status::{
    activity::ActivityRebuilds,
    compute::{StatusOptions, StatusRuntime, compute_status},
    login_path::LoginPaths,
    readers::BuiltinDoor,
    signin::{local_account_folder, login_indicator},
    usage::NativeUsage,
};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

/// Same managed-piece test as the TypeScript checklist and doctor.
pub fn integration_intact(file: &FileChange) -> bool {
    if file.action == "moved" {
        return !Path::new(&file.path).exists()
            && file.backup.as_ref().is_some_and(|p| Path::new(p).exists());
    }
    let Ok(meta) = std::fs::symlink_metadata(&file.path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(bytes) = std::fs::read(&file.path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    file.after_hash.as_deref() == Some(sha256_hex(text.as_bytes()).as_str())
        || (!file.undo.is_empty() && pieces_present(&text, &file.undo))
}

pub fn runtime() -> &'static Arc<StatusRuntime> {
    static RT: OnceLock<Arc<StatusRuntime>> = OnceLock::new();
    RT.get_or_init(|| {
        let door = BuiltinDoor::new();
        Arc::new(StatusRuntime {
            usage: NativeUsage::new(door.clone()),
            door,
            login: LoginPaths::new(),
            activity: ActivityRebuilds::new(),
        })
    })
}

pub async fn gather(ctx: &Ctx, reachable: bool) -> Result<Value, CoreError> {
    let mut facts = json!({"version": env!("CARGO_PKG_VERSION"), "planner": null, "signedIn": true, "connected": false, "service": {"installed": false, "running": false}, "link": reachable, "reviewed": false, "skipped": ctx.pacer_home.join("onboarding/skipped").exists(), "agents": [], "errors": {}});
    if !reachable && ctx.pacer_home.join("token").is_file() {
        match probe_link(ctx).await {
            Ok(link) => facts["link"] = json!(link),
            Err(error) => facts["errors"]["link"] = json!(error),
        }
    }
    // The workspace crate version is an internal value; the public version is the binary's.
    facts["version"] = json!(version());
    let probe_ctx = ctx.clone();
    let service =
        tokio::task::spawn_blocking(move || DoctorEnv::system(probe_ctx).service.status()).await;
    match service {
        Ok(Ok(s)) => facts["service"] = json!({"installed": s.installed, "running": s.running}),
        Ok(Err(e)) => facts["errors"]["service"] = json!(e),
        Err(e) => facts["errors"]["service"] = json!(e.to_string()),
    }
    let records = if pacer_doctor::ops::executor_session(ctx) {
        vec![]
    } else {
        manifest::read(ctx).unwrap_or_default()
    };
    let path = ctx.env.get("PATH").map_or("", String::as_str);
    for (id, name, bins) in [
        ("claude-code", "Claude Code", &["claude"][..]),
        ("codex", "Codex", &["codex"][..]),
        ("cursor", "Cursor", &["cursor-agent", "cursor"][..]),
        ("opencode", "OpenCode", &["opencode"][..]),
    ] {
        let cli = bins
            .iter()
            .any(|bin| pacer_doctor::env::which_in(bin, path).is_some());
        let installed = cli && records.iter().any(|(key, _)| key == id);
        if let Some(agents) = facts["agents"].as_array_mut() {
            agents
                .push(json!({"id": id, "name": name, "installed": installed, "cliInstalled": cli}));
        }
    }
    match load_strategy(&ctx.pacer_home) {
        Err(e) => facts["errors"]["strategy"] = json!(e.to_string()),
        Ok(strategy) => {
            let planner = pacer_engine::status::planner_runner_id(&strategy);
            let agent = strategy["planner"]["agent"].as_str().unwrap_or("");
            let account_id = strategy["planner"]["account"].as_str().unwrap_or("");
            let account = &strategy["accounts"][account_id];
            facts["planner"] = json!(planner);
            if !pacer_doctor::ops::executor_session(ctx) {
                let folder = local_account_folder(ctx, account).ok().flatten();
                if let Some(login) = login_indicator(ctx, agent, folder.as_deref()) {
                    facts["signedIn"] = json!(login.logged_in);
                    facts["loginCommand"] = json!(login.fix);
                }
                let key = if account["source"] != "default" {
                    format!("{agent}#{account_id}")
                } else {
                    agent.to_owned()
                };
                facts["connected"] = json!(records.iter().find(|(k, _)| k == &key).is_some_and(
                    |(_, r)| {
                        let live: Vec<_> = r.files.iter().filter(|f| f.action != "moved").collect();
                        !live.is_empty() && live.into_iter().all(integration_intact)
                    }
                ));
            }
            if agent == "claude-code"
                && !pacer_doctor::ops::executor_session(ctx)
                && pacer_doctor::checks::hook_configuration(ctx)
                    .is_some_and(|check| check.level == pacer_doctor::Level::Warn)
            {
                facts["connected"] = json!(false);
            }
            let opts = StatusOptions {
                read_only: true,
                cache_only: true,
                ..Default::default()
            };
            let status = compute_status(ctx, &strategy, &opts, runtime()).await?;
            facts["executors"] = status["executors"].clone();
            facts["verdict"] = status["providers"]
                .as_array()
                .and_then(|rows| rows.iter().find(|p| p["id"] == status["planner"]))
                .map_or(Value::Null, |p| p["verdict"].clone());
            facts["policy"] = status["policy"].clone();
        }
    }
    if facts["policy"].is_null() {
        facts["policy"] = json!({"mode": "open", "plugins": 0});
    }
    facts["reviewed"] = json!(any_reviewed(ctx)?);
    Ok(facts)
}

fn any_reviewed(ctx: &Ctx) -> Result<bool, CoreError> {
    use std::{collections::HashMap, path::PathBuf, sync::Mutex};
    type Cache = HashMap<PathBuf, (TaskStore, String, bool)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| crate::invalid("review cache lock poisoned"))?;
    if !cache.contains_key(&ctx.pacer_home) {
        let store = TaskStore::open(&ctx.pacer_home).map_err(|e| crate::invalid(e.to_string()))?;
        cache.insert(ctx.pacer_home.clone(), (store, String::new(), false));
    }
    let (store, previous, reviewed) = cache
        .get_mut(&ctx.pacer_home)
        .ok_or_else(|| crate::invalid("review cache entry missing"))?;
    if *reviewed {
        return Ok(true);
    }
    let version = store.version().map_err(|e| crate::invalid(e.to_string()))?;
    if *previous == version {
        return Ok(false);
    }
    *reviewed = store.connection().map_err(|e| crate::invalid(e.to_string()))?
        .query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE archived=0 AND CASE json_type(record,'$.review') WHEN 'true' THEN 1 WHEN 'object' THEN 1 WHEN 'array' THEN 1 WHEN 'text' THEN length(CAST(json_extract(record,'$.review') AS BLOB))>0 WHEN 'integer' THEN json_extract(record,'$.review')<>0 WHEN 'real' THEN json_extract(record,'$.review')<>0 ELSE 0 END)", [], |row| row.get(0))
        .map_err(|e| crate::invalid(e.to_string()))?;
    *previous = version;
    Ok(*reviewed)
}

pub async fn check(ctx: &Ctx, params: Value, reachable: bool) -> Result<Value, CoreError> {
    crate::params_object(&params)?;
    let facts = gather(ctx, reachable).await?;
    Ok(crate::setup_checklist::checklist_for_home(
        &ctx.pacer_home,
        &facts,
        json!(ctx.now),
    ))
}

pub fn setup_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(check(ctx, params, false))
}

pub fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        option_env!("PACER_BUILD_VERSION")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                serde_json::from_str::<Value>(include_str!("../../../package.json"))
                    .ok()
                    .and_then(|p| p["version"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "0.0.0-dev".into())
            })
    })
}

async fn probe_link(ctx: &Ctx) -> Result<bool, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let token = std::fs::read_to_string(ctx.pacer_home.join("token")).map_err(|e| e.to_string())?;
    let token = token.trim();
    if token.is_empty() || token.contains(['\r', '\n']) {
        return Ok(false);
    }
    let port = ctx
        .env
        .get("PACER_PORT")
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(4317);
    for path in ["/health", "/v3/snapshot"] {
        let healthy = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut socket = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            socket.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
            let mut head = Vec::new();
            while head.len() < 16_384 {
                let byte = socket.read_u8().await?;
                head.push(byte);
                if head.ends_with(b"\r\n\r\n") { break; }
            }
            let head = String::from_utf8_lossy(&head);
            Ok::<_, std::io::Error>(head.lines().next().and_then(|l| l.split_whitespace().nth(1)) == Some("200") && head.lines().any(|line| line.split_once(':').is_some_and(|(name, value)| name.eq_ignore_ascii_case("x-pacer") && value.trim() == "1")))
        }).await.map_err(|_| "Link probe timed out".to_owned())?.map_err(|e| e.to_string())?;
        if !healthy {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn reviewed_cache_observes_other_writers_and_is_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            1000.0,
        );
        assert!(!any_reviewed(&ctx).unwrap());
        let mut store = TaskStore::open(dir.path()).unwrap();
        let task = json!({"id":"t-20261101-184223-ea3b","rev":1,"state":"done","createdAt":1000.0,"brief":{"repo":dir.path()},"attempts":[],"review":{"verdict":"accept"}});
        store.insert(&task, 1000.0).unwrap();
        assert!(any_reviewed(&ctx).unwrap());
        store
            .update_current("t-20261101-184223-ea3b", 1001.0, |row| {
                row["archived"] = json!(true);
                Ok(())
            })
            .unwrap();
        assert!(any_reviewed(&ctx).unwrap());
    }
}
