//! Endpoint plugins, the host's side: the provider choice, and what each `endpoint.*` call is issued
//! (`src/plugins/endpoint-adapter.ts`, `endpoint-test.ts`). `pacer_endpoints::plugin` is the caller's
//! side. A key is a credential of the call: the HTTP broker sends it as the bearer, the process broker
//! puts it in the environment of `opencode`, and the plugin is told only its reference.

use crate::{
    CallError, Host,
    seal::{CallSeal, Caller, LazyCredential},
};
use pacer_endpoints::plugin::{
    EndpointGuard, EndpointPlugins, ModelsCall, PENDING_REF, TestCall, set_provider,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{CallResources, HttpResource};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const LAUNCH: Duration = Duration::from_secs(5);
const TEST: Duration = Duration::from_secs(130);
const GIT_MS: u64 = 10_000;
const AGENT_MS: u64 = 120_000;

struct PluginEndpoints {
    host: Arc<Host>,
    runtime: tokio::runtime::Handle,
}

/// Make the plugins of `host` answer for endpoint accounts until the guard drops.
pub fn register(host: &Arc<Host>, runtime: tokio::runtime::Handle) -> EndpointGuard {
    set_provider(&host.config().pacer_home, plugins(host, runtime))
}

/// The endpoint plugins of `host`, whose calls run on `runtime`.
pub fn plugins(host: &Arc<Host>, runtime: tokio::runtime::Handle) -> Arc<dyn EndpointPlugins> {
    Arc::new(PluginEndpoints {
        host: host.clone(),
        runtime,
    })
}

/// The first file named `program` on `path` a person could run, or the bare name when there is none.
pub(crate) fn which(path: &str, program: &str) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    path.split(':')
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map_or_else(|| program.to_owned(), |file| file.display().to_string())
}

fn resources(value: Value) -> Result<CallResources, CoreError> {
    serde_json::from_value(value)
        .map_err(|_| CoreError::new(Code::Internal, "endpoint call resources are malformed"))
}

/// The two writes of a configuration render (`mkdir opencode`, `write opencode/opencode.json`).
fn config_writes(ctx: &Ctx) -> Value {
    let path = pacer_endpoints::config_path(ctx);
    let dir = path.parent().unwrap_or(&ctx.pacer_home);
    json!([
        {"path": dir.display().to_string(), "kind": "directory", "operations": ["mkdir"]},
        {"path": path.display().to_string(), "kind": "file", "operations": ["write"]},
    ])
}

impl PluginEndpoints {
    /// One call within `deadline`, start and handshake included. The caller blocks; the call runs on
    /// the host's runtime from a plain thread, so it works whichever thread asked.
    fn call(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        deadline: Duration,
        seal: CallSeal,
    ) -> Result<Value, CoreError> {
        let until = Instant::now() + deadline;
        let work = async {
            self.host.ready_features(ctx, id, deadline).await?;
            if !self.host.serves(id, "endpoint") {
                return Err(CallError::Unavailable(format!(
                    "plugin {id} does not serve endpoint"
                )));
            }
            let left = until.saturating_duration_since(Instant::now());
            self.host
                .call_sealed(ctx, id, method, params, left, seal)
                .await
        };
        std::thread::scope(|scope| scope.spawn(|| self.runtime.block_on(work)).join())
            .map_err(|_| CoreError::new(Code::Internal, "the endpoint plugin call panicked"))?
            .map_err(CoreError::from)
    }
}

impl EndpointPlugins for PluginEndpoints {
    fn provider(&self, ctx: &Ctx) -> Result<Option<String>, CoreError> {
        if !self.host.is_serving() {
            return Ok(None);
        }
        let entries = self.host.snapshot(ctx)?;
        Ok(pacer_plugin_ops::extension::find(
            &entries,
            "endpoint",
            |contribution| {
                contribution["apis"]
                    .as_array()
                    .is_some_and(|apis| apis.iter().any(|api| api == "openai-compatible"))
            },
        ))
    }

    fn models(&self, ctx: &Ctx, id: &str, call: ModelsCall) -> Result<Value, CoreError> {
        let seal = CallSeal {
            caller: Caller::System,
            resources: CallResources {
                http: Some(HttpResource {
                    hosts: vec![call.host],
                    origins: Some(vec![call.origin]),
                }),
                ..CallResources::default()
            },
            lazy_credentials: call
                .key
                .map(|key| (PENDING_REF.to_owned(), key as LazyCredential))
                .into_iter()
                .collect(),
            ..CallSeal::default()
        };
        self.call(ctx, id, "endpoint.models", call.params, call.deadline, seal)
    }

    fn launch_env(&self, ctx: &Ctx, id: &str, params: Value) -> Result<Value, CoreError> {
        let seal = CallSeal {
            caller: Caller::System,
            resources: resources(json!({"writes": config_writes(ctx)}))?,
            write_root: Some(ctx.pacer_home.clone()),
            ..CallSeal::default()
        };
        self.call(ctx, id, "endpoint.launchEnv", params, LAUNCH, seal)
    }

    fn test(&self, ctx: &Ctx, id: &str, call: TestCall) -> Result<Value, CoreError> {
        let path = ctx.env.get("PATH").map_or("/usr/bin:/bin", String::as_str);
        let repository = call.repository.display().to_string();
        let mut agent = call.argv;
        if let Some(program) = agent.first_mut() {
            *program = which(path, program);
        }
        let mut agent_env = call.env.clone();
        agent_env.insert(
            pacer_endpoints::OPENCODE_CONFIG_ENV.to_owned(),
            pacer_endpoints::config_path(ctx).display().to_string(),
        );
        let before_agent = call.before_agent;
        let seal = CallSeal {
            caller: Caller::System,
            resources: resources(json!({
                "reads": [{"path": call.repository.join("hello.txt").display().to_string(), "kind": "file"}],
                "writes": config_writes(ctx),
                "commands": [
                    {"argv": [which(path, "git"), "init", "-q", repository], "timeoutMs": GIT_MS,
                     "cwd": repository, "env": call.env},
                    {"argv": agent, "timeoutMs": AGENT_MS,
                     "cwd": repository, "env": agent_env, "secretEnv": call.secret_env},
                ],
            }))?,
            write_root: Some(ctx.pacer_home.clone()),
            lazy_credentials: call.credentials.into_iter().collect(),
            endpoint_test: Some(Arc::new(move |program| {
                if program == "git" {
                    Ok(None)
                } else {
                    before_agent().map(|copy| {
                        let name = pacer_endpoints::OPENCODE_CONFIG_ENV.to_owned();
                        Some((name, copy.display().to_string()))
                    })
                }
            })),
            ..CallSeal::default()
        };
        self.call(ctx, id, "endpoint.test", call.params, TEST, seal)
    }
}
