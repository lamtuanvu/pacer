//! The way native operations reach an installed planner plugin (A14): the serving plugin host
//! of this process, behind `pacer_planners::lease::ProviderLane`. Plugins run only in the
//! service, so a door with no serving host has no provider (the compiled-in planners still
//! serve their bundle).
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_planners::lease::{Answer, LaneCall, Provider, ProviderLane, Refusal};
use pacer_plugin_host::ScopeRoots;
use pacer_plugin_registry::{CallDelegate, CallError, CallSeal, Caller, Host};
use serde_json::Value;
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, mpsc},
    time::Duration,
};

/// The planner plugins of the serving host.
pub struct HostLane {
    pub host: Arc<Host>,
    pub ctx: Ctx,
}

/// Enabled as TypeScript counts it (`ENABLED`): not failing, not disabled, not waiting for a grant.
const ENABLED: [&str; 3] = ["idle", "starting", "ready"];
/// The plugin starts and answers its hello within this when its features are asked.
const START: Duration = Duration::from_secs(10);

enum Message {
    Ask(
        String,
        Value,
        tokio::sync::oneshot::Sender<Result<Value, Refusal>>,
    ),
    Done(Result<Value, CallError>),
}

/// The plugin's requests, handed to the thread that owns the install transaction.
struct Channel(mpsc::Sender<Message>);

impl CallDelegate for Channel {
    fn answer<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Refusal>> + Send + 'a>> {
        Box::pin(async move {
            let gone = || {
                (
                    "plugin_unavailable".to_owned(),
                    "the planner call ended".to_owned(),
                )
            };
            let (reply, answer) = tokio::sync::oneshot::channel();
            self.0
                .send(Message::Ask(method.to_owned(), params, reply))
                .map_err(|_| gone())?;
            answer.await.map_err(|_| gone())?
        })
    }
}

fn unavailable(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::PluginUnavailable, message)
}

/// The runtime the plugin host runs on: this one, or (for a thread of its own, like a doctor
/// check) the one the serving host was built on.
///
/// A thread of a current-thread runtime cannot wait here: the call it waits for needs that very
/// thread, so it is refused rather than left to hang. A worker or blocking thread of the
/// multi-threaded service (which gives its core away), and a thread outside any runtime (which
/// uses the serving host's runtime), may wait.
fn runtime() -> Result<tokio::runtime::Handle, CoreError> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread => {
            Err(unavailable(
                "a planner call cannot run on the only thread of its runtime",
            ))
        }
        Ok(handle) => Ok(handle),
        Err(_) => pacer_plugin_registry::serving_runtime()
            .ok_or_else(|| unavailable("the plugin host is not running")),
    }
}

/// Runs `work`, which blocks this thread on tasks the runtime must run. A worker of the
/// multi-threaded service gives its core away first: a task it spawned would otherwise wait in
/// the worker's own queue for ever.
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

/// Runs `future` on the runtime and waits for it on this thread, which is one that may block (a
/// blocking-pool thread, or a worker of the multi-threaded service).
fn wait<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
) -> Result<T, CoreError> {
    let handle = runtime()?;
    let (tx, rx) = mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(future.await);
    });
    blocking(|| rx.recv()).map_err(|_| unavailable("the planner call ended without an answer"))
}

impl HostLane {
    /// The enabled plugin (by lexical id) whose planner contribution serves every one of `agents`.
    fn serving(&self, agents: &[&str]) -> Result<Option<Provider>, CoreError> {
        let mut found: Vec<_> = self
            .host
            .snapshot(&self.ctx)?
            .into_iter()
            .filter(|entry| ENABLED.contains(&entry.state.as_str()))
            .filter(|entry| {
                entry
                    .manifest
                    .as_ref()
                    .and_then(|m| m["contributes"]["planner"]["agents"].as_array())
                    .is_some_and(|served| {
                        agents.iter().all(|want| served.iter().any(|a| a == want))
                    })
            })
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        let Some(entry) = found.into_iter().next() else {
            return Ok(None);
        };
        let manifest = entry.manifest.unwrap_or(Value::Null);
        let capabilities = manifest["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let scopes = c["scopes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect();
                Some((c["name"].as_str()?.to_owned(), scopes))
            })
            .collect();
        let granted = entry.grant["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str().map(str::to_owned))
            .collect();
        Ok(Some(Provider {
            id: entry.id,
            capabilities,
            granted,
        }))
    }
}

impl ProviderLane for HostLane {
    fn provider(&self, agent: &str) -> Result<Option<Provider>, CoreError> {
        self.serving(&[agent])
    }

    fn provider_for_all(&self, agents: &[&str]) -> Result<Option<Provider>, CoreError> {
        self.serving(agents)
    }

    fn declares(
        &self,
        provider: &Provider,
        capability: &str,
        path: &str,
        directory: bool,
        account_home: Option<&str>,
    ) -> bool {
        let Some(scopes) = provider.capabilities.get(capability) else {
            return false;
        };
        let roots = ScopeRoots {
            home: Some(self.ctx.home.to_string_lossy().into_owned()),
            pacer_home: Some(self.ctx.pacer_home.to_string_lossy().into_owned()),
            account_home: account_home.map(str::to_owned),
        };
        if directory {
            roots.declares_directory(scopes, path)
        } else {
            roots.declares_path(scopes, path)
        }
        .unwrap_or(false)
    }

    fn features(&self, provider: &Provider) -> Result<Vec<String>, CoreError> {
        let (host, ctx, id) = (
            Arc::clone(&self.host),
            self.ctx.clone(),
            provider.id.clone(),
        );
        wait(async move { host.ready_features(&ctx, &id, START).await })?.map_err(CoreError::from)
    }

    fn call(&self, call: LaneCall<'_>, answer: Answer<'_>) -> Result<Value, CoreError> {
        let (tx, rx) = mpsc::channel();
        let seal = CallSeal {
            caller: Caller::Operator,
            delegate: Some(Arc::new(Channel(tx.clone()))),
            account_home: call.account_home.map(PathBuf::from),
            ..CallSeal::default()
        };
        let (host, ctx) = (Arc::clone(&self.host), self.ctx.clone());
        let (id, method, params, deadline) = (
            call.provider.to_owned(),
            call.method.to_owned(),
            call.params,
            call.deadline,
        );
        let handle = runtime()?;
        handle.spawn(async move {
            let result = host
                .call_sealed(&ctx, &id, &method, params, deadline, seal)
                .await;
            let _ = tx.send(Message::Done(result));
        });
        blocking(|| {
            loop {
                match rx.recv() {
                    Ok(Message::Ask(method, params, reply)) => {
                        let _ = reply.send(answer(&method, params));
                    }
                    Ok(Message::Done(result)) => return result.map_err(CoreError::from),
                    Err(_) => return Err(unavailable("the planner call ended without an answer")),
                }
            }
        })
    }
}

/// `Planner check <target>` of the doctor: the canonical bundle's own read of the record's files
/// when it is on, otherwise an installed planner plugin's report (`plannerCheck`).
pub struct DoctorPlannerCheck;

impl pacer_doctor::PlannerChecker for DoctorPlannerCheck {
    fn intact(
        &self,
        ctx: &Ctx,
        target: &str,
        record: &pacer_agent_connect::record::PlannerRecord,
    ) -> Result<bool, CoreError> {
        let registry = super::plugin_skills::registry(ctx)?;
        if super::plugin_skills::bundle_enabled(ctx)? {
            return pacer_planners::external::check_bundle(ctx, &registry, target, record);
        }
        let fs = pacer_agent_connect::ops::fs_for(ctx, registry.targets())?;
        let lane = super::plugin_skills::lane(ctx)
            .ok_or_else(|| unavailable("planner check plugin unavailable"))?;
        let reply = pacer_planners::external::check_record(
            ctx,
            &*lane,
            registry.targets(),
            &fs,
            target,
            record,
            record.folder.as_deref(),
        )?;
        Ok(reply["intact"] == true)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::runtime;

    #[tokio::test(flavor = "current_thread")]
    async fn a_task_on_a_current_thread_runtime_is_refused_not_hung() {
        let error = tokio::spawn(async { runtime().unwrap_err() })
            .await
            .unwrap();
        assert_eq!(
            error.message,
            "a planner call cannot run on the only thread of its runtime"
        );
    }
}
