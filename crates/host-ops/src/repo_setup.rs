//! Native `host.repo.setup`: the port of `setup` / `setupJob` in
//! `src/remote/hosts.ts`. The local checkout search runs over the service's own
//! working directory and the task repos; every SSH leg (clone checkout probe,
//! clone, identity and the final check) goes through one S2 extension call into
//! the bundled plugins (SEC-6).
#![allow(clippy::result_large_err)]
use crate::{
    check,
    jobs::{FileJobs, Jobs},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::extension::ExtensionCalls;
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

type FutureResult<'a> = Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>>;

/// The steps injected into the setup job. `skip` without a detail writes no
/// `detail` field, as `StepApi.skip(name)` does in TypeScript.
struct Steps<'a> {
    ctx: &'a Ctx,
    id: &'a str,
    jobs: &'a dyn Jobs,
}

impl Steps<'_> {
    fn change(&self, name: &str, state: &str, detail: Option<&str>) {
        let _ = self.jobs.step(self.ctx, self.id, name, state, detail);
    }
    fn pass(&self, name: &str) {
        self.change(name, "passed", None);
    }
    fn fail(&self, name: &str, detail: &str) {
        self.change(name, "failed", Some(detail));
    }
    fn skip(&self, name: &str, detail: Option<&str>) {
        self.change(name, "skipped", detail);
    }
}

/// `setupJob`: find the local checkout and start the three-step job immediately.
pub fn start<'a>(
    ctx: &'a Ctx,
    params: Value,
    jobs: &'a (dyn Jobs + 'a),
    plugins: Box<dyn ExtensionCalls>,
    wait: bool,
) -> FutureResult<'a> {
    Box::pin(async move {
        let alias = params["alias"].as_str().unwrap_or_default().to_owned();
        let key = params["key"].as_str().unwrap_or_default().to_lowercase();
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .map_err(|_| CoreError::new(Code::Internal, "strategy unavailable"))?;
        let host = strategy["hosts"].get(&alias).ok_or_else(|| {
            CoreError::new(Code::InvalidInput, format!("unknown host {alias}"))
        })?;
        if !pacer_lifecycle::hosts::canonical(&key) || host["repos"].get(&key).is_none() {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!("repo not mapped on {alias}"),
            )
            .hint("Use a mapped canonical host/owner/repo key."));
        }
        let path = host["repos"][&key].as_str().unwrap_or_default().to_owned();
        let mut candidates = vec![std::env::current_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default()];
        if let Ok(mut store) = TaskStore::open(&ctx.pacer_home) {
            if let Ok(tasks) = store.list(&pacer_store::TaskFilter::default()) {
                for task in tasks {
                    if let Some(repo) = task["brief"]["repo"].as_str() {
                        candidates.push(repo.to_owned());
                    }
                }
            }
        }
        let mut found = None;
        for candidate in candidates {
            let local = check::local_repo(ctx, &candidate);
            if local["key"].as_str() == Some(&key) {
                found = Some((candidate, local));
                break;
            }
        }
        let Some((repo, local)) = found else {
            return Err(CoreError::new(Code::InvalidInput, "local repo checkout not found")
                .hint("Run pacer host setup from the local checkout, or delegate a task for that repo first."));
        };
        let clone = params.get("clone").map_or(true, |v| !matches!(v, Value::Bool(false)));
        let identity = params.get("identity").map_or(true, |v| !matches!(v, Value::Bool(false)));
        let names = ["Clone", "Set identity", "Check"];
        let (mut job, created) = jobs.start(ctx, "host.repo.setup", &format!("{alias}:{key}"), &names)?;
        let id = job["id"].as_str().unwrap_or_default().to_owned();
        if !created {
            return Ok(json!({"job": job}));
        }
        let work_jobs: Box<dyn Jobs> = Box::new(FileJobs);
        if wait {
            let result = run(ctx, &alias, &key, &repo, &path, &local, clone, identity, &id,
                work_jobs.as_ref(), plugins).await;
            let _ = work_jobs.settle(ctx, &id, result.as_ref().err());
            return Ok(json!({"job": work_jobs.get(ctx, &id).unwrap_or(job)}));
        }
        job = jobs.get(ctx, &id).unwrap_or(job);
        let work_ctx = ctx.clone();
        tokio::spawn(async move {
            let result = run(
                &work_ctx, &alias, &key, &repo, &path, &local, clone, identity, &id,
                work_jobs.as_ref(), plugins,
            )
            .await;
            let _ = work_jobs.settle(&work_ctx, &id, result.as_ref().err());
        });
        Ok(json!({"job": job}))
    })
}

/// The reference `setup` (`src/remote/hosts.ts:257-294`).
async fn run(
    ctx: &Ctx,
    alias: &str,
    key: &str,
    repo: &str,
    path: &str,
    local: &Value,
    clone: bool,
    identity: bool,
    id: &str,
    jobs: &dyn Jobs,
    mut plugins: Box<dyn ExtensionCalls>,
) -> Result<Value, CoreError> {
    let steps = Steps { ctx, id, jobs };
    if clone {
        steps.change("Clone", "running", None);
        let exists = checkout_exists(&mut plugins, ctx, alias, path).await?;
        if !exists {
            let result = plugins
                .call(
                    ctx,
                    "pacer-ssh",
                    "host.clone",
                    json!({"alias": alias, "repo": repo, "key": key, "path": path,
                        "origin": local["origin"].as_str().unwrap_or_default()}),
                )
                .await?;
            if result["code"].as_i64().unwrap_or(0) != 0 {
                return Err(CoreError::new(
                    Code::InvalidInput,
                    format!("clone failed on {alias}"),
                ));
            }
            steps.pass("Clone");
        } else {
            steps.skip("Clone", Some("checkout already exists"));
        }
    } else {
        steps.skip("Clone", None);
    }

    if identity {
        steps.change("Set identity", "running", None);
        let name = local["name"].as_str().unwrap_or_default();
        let email = local["email"].as_str().unwrap_or_default();
        if name.is_empty() || email.is_empty() {
            return Err(CoreError::new(
                Code::InvalidInput,
                "local repo needs user.name and user.email",
            ));
        }
        let result = plugins
            .call(
                ctx,
                "pacer-remote-caller",
                "remoteCaller.identity",
                json!({"alias": alias, "repo": repo, "path": path, "name": name, "email": email}),
            )
            .await?;
        if result["code"].as_i64().unwrap_or(0) != 0 {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!("identity setup failed on {alias}"),
            ));
        }
        steps.pass("Set identity");
    } else {
        steps.skip("Set identity", None);
    }

    steps.change("Check", "running", None);
    let prepared = check::prepare(ctx, alias, Some(repo))?
        .ok_or_else(|| CoreError::new(Code::Internal, "host check could not start"))?;
    let quiet = check::Steps::new(ctx, "", jobs);
    let result = check::perform(ctx, &prepared, &quiet, plugins).await?;
    if crate::check::truthy(&result["ok"]) {
        steps.pass("Check");
    } else {
        let detail = result["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|check| !crate::check::truthy(&check["ok"]))
            .map(|check| format!("{}: {}", check["name"].as_str().unwrap_or_default(),
                check["detail"].as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("; ");
        steps.fail("Check", &detail);
    }
    Ok(result)
}

/// `checkoutExists` (`src/remote/hosts.ts:250-256`).
async fn checkout_exists(
    plugins: &mut Box<dyn ExtensionCalls>,
    ctx: &Ctx,
    alias: &str,
    path: &str,
) -> Result<bool, CoreError> {
    // TypeScript swallows a failed probe (`.catch(() => null)`) and reports
    // `host {alias} unreachable`, not the plugin's own error. Do the same so a
    // down host maps to the same job error on both doors.
    let result = plugins
        .call(ctx, "pacer-ssh", "host.checkConfigured", json!({"alias": alias, "repo": path}))
        .await
        .ok();
    let checks = result.as_ref().and_then(|result| result["checks"].as_array());
    let single = checks.is_some_and(|checks| {
        checks.len() == 1 && checks[0]["name"].as_str() == Some("checkout")
    });
    let exists = result.as_ref().and_then(|result| result["facts"]["exists"].as_str());
    if !single || !matches!(exists, Some("0" | "1")) {
        return Err(CoreError::new(Code::InvalidInput, format!("host {alias} unreachable")));
    }
    Ok(exists == Some("1"))
}
