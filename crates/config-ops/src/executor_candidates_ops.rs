//! Native `executor.setup.candidates` (`detectCandidates` in
//! `src/endpoints/detect.ts`): OpenCode sign-ins (`opencode auth list`), the
//! OpenCode config providers, the public catalog (fresh, fetched, or the stale
//! copy when its host is down) and the two fixed local model servers, probed
//! over loopback HTTP with the probe timeout.
#![allow(clippy::result_large_err)]
use crate::executor_setup_ops::{classify, enforcement, load_catalog, params_map};
use crate::setup_effects::{SetupEffects, which};
use pacer_config::strategy::load_strategy;
use pacer_endpoints::{
    Discovery,
    local::{LocalServer, PROBE_TIMEOUT, local_servers, probe_local},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Map, Value, json};

fn models(catalog: &Map<String, Value>, id: &str) -> Vec<Value> {
    catalog
        .get(id)
        .and_then(|p| p["models"].as_array())
        .cloned()
        .unwrap_or_default()
}

/// The OpenCode runner using an account, as `addedBy` in detect.ts.
fn account_runner<'a>(runners: &'a Value, account: &Value) -> Option<&'a Value> {
    runners
        .as_object()?
        .values()
        .find(|r| r["agent"] == "opencode" && r["account"] == *account)
}

/// `added` and `model` for a candidate. An account counts only while an
/// OpenCode executor still uses it, so a left-behind account does not lock its
/// provider out of setup; `model` drops the provider prefix.
fn added_by(
    accounts: &Value,
    runners: &Value,
    provider: &str,
    base_url: Option<&str>,
) -> Map<String, Value> {
    let account = accounts
        .as_object()
        .into_iter()
        .flat_map(|all| all.values())
        .find(|a| {
            ((a["source"] == "opencode" && a["provider"] == provider)
                || base_url.is_some_and(|url| a["connection"]["base_url"] == url))
                && account_runner(runners, &a["name"]).is_some()
        });
    let mut out = Map::new();
    let Some(account) = account else {
        out.insert("added".into(), Value::Null);
        return out;
    };
    out.insert("added".into(), account["name"].clone());
    let model = account_runner(runners, &account["name"]).and_then(|r| r["model"].as_str());
    let prefix = format!("{provider}/");
    out.insert(
        "model".into(),
        model.map_or(Value::Null, |m| m.strip_prefix(&prefix).unwrap_or(m).into()),
    );
    out
}

/// How many models each local server lists (`None`: none listed), and each distinct reason a probe
/// could not run: no endpoint plugin is on, or the installed one failed. Every probe settles on its own.
fn probes(ctx: &Ctx, servers: &[LocalServer]) -> (Vec<Option<usize>>, Vec<String>) {
    let plugin = match pacer_account_ops::net::endpoint_plugin(ctx) {
        Ok(plugin) => plugin,
        Err(_) if servers.is_empty() => return (Vec::new(), Vec::new()),
        Err(error) => return (vec![None; servers.len()], vec![error.message]),
    };
    let Some(plugin) = plugin else {
        let found = probe_local(servers).into_iter().map(|probe| match probe {
            Discovery::Listed(models) => Some(models.len()),
            Discovery::Failed { .. } => None,
        });
        return (found.collect(), Vec::new());
    };
    let replies: Vec<_> = std::thread::scope(|scope| {
        let calls: Vec<_> = servers
            .iter()
            .map(|s| scope.spawn(|| plugin.discover(ctx, &s.base_url, None, Some(PROBE_TIMEOUT))))
            .collect();
        calls.into_iter().map(|call| call.join()).collect()
    });
    let mut failures: Vec<String> = Vec::new();
    let mut found = Vec::new();
    for reply in replies {
        let reply = reply
            .unwrap_or_else(|_| Err(CoreError::new(Code::Internal, "local probe failed")))
            .map_err(|error| {
                if !failures.contains(&error.message) {
                    failures.push(error.message);
                }
            });
        found.push(
            reply
                .ok()
                .and_then(|r| r["models"].as_array().map(Vec::len)),
        );
    }
    (found, failures)
}

/// A candidate object in detect.ts key order: `added`/`model` before `usage`.
fn candidate(fields: Value, added: Map<String, Value>, usage: Value) -> Value {
    let mut out = fields.as_object().cloned().unwrap_or_default();
    out.extend(added);
    out.insert("usage".into(), usage);
    Value::Object(out)
}

pub(crate) async fn candidates(
    ctx: &Ctx,
    params: Value,
    _effects: &mut dyn SetupEffects,
) -> Result<Value, CoreError> {
    enforcement(ctx)?;
    params_map(&params)?;
    let strategy = load_strategy(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let accounts = &strategy["accounts"];
    let runners = &strategy["runners"];
    let opencode = which(ctx, "opencode").is_some();
    let mut notes = Vec::new();
    if !opencode {
        notes.push(
            "Install OpenCode to use providers you have signed in to or connect new ones."
                .to_owned(),
        );
    }
    let servers = local_servers(ctx);
    let (probe_ctx, probed) = (ctx.clone(), servers.clone());
    let process = pacer_account_ops::net::process_for(ctx);
    let (probes, catalog, signed) = tokio::join!(
        tokio::task::spawn_blocking(move || probes(&probe_ctx, &probed)),
        load_catalog(ctx),
        async {
            if opencode {
                pacer_models::signed_in_providers(&process).await
            } else {
                Some(vec![])
            }
        }
    );
    let (probes, failures) =
        probes.map_err(|_| CoreError::new(Code::Internal, "local probe failed"))?;
    if signed.is_none() {
        notes.push("Could not read OpenCode sign-ins; showing other options.".into());
    }
    for failure in failures {
        notes.push(format!("Could not check local model servers: {failure}"));
    }
    let providers = catalog.as_ref().map(|c| c.providers.clone());
    let empty = Map::new();
    let catalog_map = providers.as_ref().unwrap_or(&empty);
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if opencode {
        let configured = pacer_models::config_providers(
            &ctx.home,
            ctx.env.get("XDG_CONFIG_HOME").map(String::as_str),
        );
        for (id, name) in signed.unwrap_or_default().into_iter().chain(configured) {
            if !seen.insert(id.clone()) {
                continue;
            }
            let added = added_by(accounts, runners, &id, None);
            candidates.push(candidate(
                json!({"group":"signed_in","provider":id,"name":name}),
                added,
                classify(&id, &models(catalog_map, &id)),
            ));
        }
    }
    for (server, probe) in servers.iter().zip(&probes) {
        if let Some(listed) = probe {
            let added = added_by(
                accounts,
                runners,
                server.provider,
                Some(server.base_url.as_str()),
            );
            candidates.push(candidate(
                json!({"group":"local","provider":server.provider,"name":server.name,"base_url":server.base_url,"models":listed}),
                added,
                json!({"usage":"unmetered","known":true}),
            ));
        }
    }
    if opencode {
        for p in catalog_map.values() {
            let id = p["id"].as_str().unwrap_or_default();
            let models = p["models"].as_array().cloned().unwrap_or_default();
            if seen.contains(id) || id == "ollama" || id == "lmstudio" || models.is_empty() {
                continue;
            }
            let added = added_by(accounts, runners, id, None);
            candidates.push(candidate(
                json!({"group":"catalog","provider":id,"name":p["name"]}),
                added,
                classify(id, &models),
            ));
        }
    }
    let freshness = match &catalog {
        None => "offline",
        Some(c) if c.stale => "stale",
        Some(_) => "fresh",
    };
    Ok(json!({"candidates":candidates,"opencode":opencode,"catalog":freshness,"notes":notes}))
}

#[cfg(test)]
mod added_tests {
    use super::*;

    #[test]
    fn an_account_counts_as_added_only_while_an_opencode_runner_uses_it() {
        let accounts =
            json!({"go": {"name": "go", "source": "opencode", "provider": "opencode-go"}});
        let orphan = added_by(&accounts, &json!({}), "opencode-go", None);
        assert_eq!(Value::Object(orphan), json!({"added": null}));
        let runners = json!({"opencode#go": {"agent": "opencode", "account": "go", "model": "opencode-go/kimi-k3"}});
        let live = added_by(&accounts, &runners, "opencode-go", None);
        assert_eq!(
            Value::Object(live),
            json!({"added": "go", "model": "kimi-k3"})
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod network_tests {
    use super::*;
    use std::io::{Read, Write};

    struct NoEffects;
    impl SetupEffects for NoEffects {
        fn call(&mut self, _: Value) -> pacer_foundation::api::OpFuture<'_> {
            Box::pin(async { Err(CoreError::new(Code::Internal, "no core effects")) })
        }
    }

    /// A one-model OpenAI-style server on an ephemeral port.
    fn local_server() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = r#"{"data":[{"id":"llama"},{"id":"qwen"}]}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    fn closed_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn ctx(dir: &std::path::Path, ports: &str) -> Ctx {
        let env = std::collections::HashMap::from([
            ("PACER_TEST_LOCAL_SERVER_PORTS".to_owned(), ports.to_owned()),
            (
                "PACER_TEST_CATALOG_URL".to_owned(),
                "http://127.0.0.1:1/api.json".to_owned(),
            ),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ]);
        let ctx = Ctx::with(dir.join("home"), dir.join("pacer"), env, 100_000.0);
        std::fs::create_dir_all(dir.join("pacer/cache")).unwrap();
        std::fs::write(
            dir.join("pacer/strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
        )
        .unwrap();
        // Fetched long ago: stale, and the catalog host is down.
        std::fs::write(
            dir.join("pacer/cache/models.json"),
            json!({"fetchedAt": 1.0, "providers": {"acme": {"id":"acme","name":"Acme","env":[],"api":null,
                "models":[{"id":"m","name":"M","toolCall":true,"input":["text"],"output":["text"],
                "context":1000,"outputLimit":null,"costIn":1,"costOut":null,"release":null}]}}})
            .to_string(),
        )
        .unwrap();
        ctx
    }

    #[tokio::test]
    async fn a_listening_local_server_is_a_candidate_and_a_closed_port_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let open = local_server();
        let ctx = ctx(dir.path(), &format!("{open},{}", closed_port()));
        let started = std::time::Instant::now();
        let out = candidates(&ctx, json!({}), &mut NoEffects).await.unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        let groups: Vec<_> = out["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["group"].as_str().unwrap(),
                    c["provider"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(groups, [("local", "ollama")]);
        assert_eq!(out["candidates"][0]["models"], 2);
        assert_eq!(
            out["candidates"][0]["base_url"],
            format!("http://127.0.0.1:{open}/v1")
        );
        // No opencode on PATH: no signed-in or catalog groups, but the stale catalog is reported.
        assert_eq!(out["opencode"], false);
        assert_eq!(out["catalog"], "stale");
    }

    #[tokio::test]
    async fn with_no_cache_and_no_host_the_catalog_is_offline() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), &format!("{0},{0}", closed_port()));
        std::fs::remove_file(dir.path().join("pacer/cache/models.json")).unwrap();
        let out = candidates(&ctx, json!({}), &mut NoEffects).await.unwrap();
        assert_eq!(out["catalog"], "offline");
        assert_eq!(out["candidates"], json!([]));
    }
}
