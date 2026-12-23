//! Installed usage readers, notifiers and observation sources, the host's side of
//! `pacer_plugin_ops::consumers` (`src/plugins/usage-broker.ts`, `notifier-resources.ts`,
//! `src/dispatch/plugin-adapters.ts`): what each call is issued, how long it has, and the check of its
//! result. A usage reader gets the account's Codex logs, one store and one fixed command; a notifier the
//! platform's one command with this message's text; an observation source nothing.

use crate::{
    CallError, Host,
    discover::list_root,
    endpoint::which,
    seal::{CallSeal, Caller, FeatureCall},
    usage_state::{StateStore, StoreKind},
};
use futures::future::join_all;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{CallResources, CommandResource};
use pacer_plugin_ops::{
    consumers::{
        AskError, ConsumerGuard, ConsumerPlugins, NOTIFY_DEADLINE, UsageAnswer, UsageAsk,
        set_provider,
    },
    public::Entry,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
    time::{Instant, timeout_at},
};

/// `usage.read` and `observation.observe` (`EXTENSION_METHODS`).
const USAGE: Duration = Duration::from_secs(10);
const OBSERVE: Duration = Duration::from_secs(5);
/// `CallAdmission`: calls running at once, and calls that may wait for one of those places.
const RUNNING: usize = 8;
const WAITING: usize = 32;

/// Bounds the calls these features make together, so a slow plugin cannot pile them up.
struct Admission {
    running: Arc<Semaphore>,
    /// Calls admitted and not yet done, running or waiting.
    held: Arc<Mutex<usize>>,
}

/// One admitted call's place; dropping it lets the next one in.
struct Place(Arc<Mutex<usize>>);

impl Drop for Place {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    }
}

impl Admission {
    fn new() -> Self {
        Self {
            running: Arc::new(Semaphore::new(RUNNING)),
            held: Arc::default(),
        }
    }

    async fn enter(&self, until: Instant) -> Result<(Place, OwnedSemaphorePermit), CallError> {
        {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if *held >= RUNNING + WAITING {
                return Err(CallError::Unavailable(
                    "plugin registry call capacity exhausted".into(),
                ));
            }
            *held += 1;
        }
        let place = Place(self.held.clone());
        match timeout_at(until, self.running.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok((place, permit)),
            _ => Err(CallError::Timeout(
                "plugin call passed its absolute deadline".into(),
            )),
        }
    }
}

struct Asker {
    host: Arc<Host>,
    admission: Admission,
    /// Why the plugins folder cannot be used, once it was reported.
    reported: Mutex<Option<String>>,
}

struct PluginConsumers {
    asker: Arc<Asker>,
    runtime: tokio::runtime::Handle,
}

/// Make the installed plugins of `host` answer these features until the guard drops.
pub(crate) fn register(host: &Arc<Host>, runtime: tokio::runtime::Handle) -> ConsumerGuard {
    set_provider(
        &host.config().pacer_home,
        Arc::new(PluginConsumers {
            asker: Arc::new(Asker {
                host: host.clone(),
                admission: Admission::new(),
                reported: Mutex::default(),
            }),
            runtime,
        }),
    )
}

/// The plugin's own `{message, data: {code}}` reply, which the host reports inside its own text.
fn own_reply(id: &str, text: &str) -> Option<String> {
    let reply = text
        .strip_prefix(&format!("plugin {id}: plugin process is unavailable: "))
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .filter(Value::is_object)?;
    Some(reply["message"].as_str().unwrap_or_default().to_owned())
}

impl Asker {
    /// The registry's rows. With a plugins folder that cannot be listed there is no installed plugin to
    /// ask, and the bundled rows remain: pacer's own readers and notifier need nothing from that folder.
    /// Only these features may read it so; a policy that cannot be read still refuses.
    fn entries(&self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        let listed = self.host.snapshot(ctx);
        let problem = match &listed {
            Ok(_) => None,
            Err(_) => list_root(&self.host.config().pacer_home).err(),
        };
        self.report(ctx, problem.as_deref());
        if problem.is_none() {
            return listed;
        }
        let (config, _) = self.host.grants(ctx)?;
        Ok(self.host.bundled_rows(ctx, &config))
    }

    /// One activity line when the folder becomes unusable or the reason changes, not one per call.
    fn report(&self, ctx: &Ctx, problem: Option<&str>) {
        let mut reported = self.reported.lock().unwrap_or_else(|e| e.into_inner());
        if reported.as_deref() == problem {
            return;
        }
        *reported = problem.map(str::to_owned);
        drop(reported);
        if let Some(problem) = problem {
            let text = format!("Installed plugins are not used: {problem}");
            let line = json!({"kind": "plugin_state", "level": "warn", "text": text});
            let _ = pacer_store::append_activity(ctx, line);
        }
    }

    /// One call within `deadline`: admission, start and handshake included.
    async fn ask(
        &self,
        ctx: &Ctx,
        (id, point, method): (&str, &str, &str),
        params: Value,
        deadline: Duration,
        seal: CallSeal,
    ) -> Result<Value, AskError> {
        let until = Instant::now() + deadline;
        let left = || until.saturating_duration_since(Instant::now());
        let call = async {
            let _place = self.admission.enter(until).await?;
            self.host.ready_features(ctx, id, left()).await?;
            if !self.host.serves(id, point) {
                return Err(CallError::Unavailable(format!(
                    "plugin {id} does not serve {point}"
                )));
            }
            self.host
                .call_sealed(ctx, id, method, params, left(), seal)
                .await
        };
        call.await.map_err(|error| match &error {
            CallError::Unavailable(text) => own_reply(id, text)
                .map(AskError::Plugin)
                .unwrap_or_else(|| AskError::Pacer(error.into())),
            _ => AskError::Pacer(error.into()),
        })
    }
}

fn malformed(what: &str) -> AskError {
    AskError::Pacer(CoreError::new(
        Code::Internal,
        format!("{what} call resources are malformed"),
    ))
}

fn refused(message: &str) -> AskError {
    AskError::Pacer(CoreError::new(Code::PluginRefused, message))
}

/// `ctx.which` for the program of each command, before the plugin can ask for one.
fn pin(ctx: &Ctx, commands: &mut [CommandResource]) {
    let path = ctx.env.get("PATH").map_or("", String::as_str);
    for command in commands {
        if let Some(program) = command.argv.first_mut() {
            *program = which(path, program);
        }
    }
}

/// `usageCallSpec`'s resources (built by `pacer-status`) as a seal.
fn usage_seal(ctx: &Ctx, ask: &UsageAsk) -> Option<CallSeal> {
    let mut resources: CallResources = serde_json::from_value(json!({
        "reads": ask.resources["reads"], "commands": ask.resources["commands"],
    }))
    .ok()?;
    pin(ctx, &mut resources.commands);
    let stores = ask.resources["stores"]
        .as_array()?
        .iter()
        .map(|store| {
            Some(StateStore {
                id: store["id"].as_str()?.to_owned(),
                path: PathBuf::from(store["path"].as_str()?),
                kind: match store["kind"].as_str()? {
                    "cursors" => StoreKind::Cursors,
                    "cache" => StoreKind::Cache,
                    _ => return None,
                },
                version: store["version"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok()),
                root: store["root"].as_str().map(PathBuf::from),
            })
        })
        .collect::<Option<_>>()?;
    Some(CallSeal {
        caller: Caller::System,
        resources,
        stores,
        feature: Some(FeatureCall { usage: true }),
        account_home: ask.account_home.as_ref().map(PathBuf::from),
        ..CallSeal::default()
    })
}

/// `notifierResources`: the one command that shows this message, or nothing on another platform.
fn notify_command(platform: &str, title: &str, body: &str) -> Vec<CommandResource> {
    let fixed: &[&str] = match platform {
        "macos" => &[
            "osascript",
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
        ],
        "linux" => &["notify-send", "--"],
        _ => return Vec::new(),
    };
    vec![CommandResource {
        argv: fixed
            .iter()
            .chain([&title, &body])
            .map(|part| (*part).to_owned())
            .collect(),
        timeout_ms: NOTIFY_DEADLINE.as_millis() as u64,
        ..CommandResource::default()
    }]
}

impl ConsumerPlugins for PluginConsumers {
    fn entries(&self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        self.asker.entries(ctx)
    }

    fn usage<'a>(&'a self, ctx: &'a Ctx, id: &'a str, ask: UsageAsk) -> UsageAnswer<'a> {
        Box::pin(async move {
            let seal = usage_seal(ctx, &ask).ok_or_else(|| malformed("usage"))?;
            let target = (id, "usage", "usage.read");
            let reading = self.asker.ask(ctx, target, ask.params, USAGE, seal).await?;
            if !reading::valid(&reading) {
                return Err(refused("usage reader returned an invalid reading"));
            }
            Ok(reading)
        })
    }

    fn notify(&self, ctx: &Ctx, id: &str, message: Value) -> Result<bool, AskError> {
        let text = |key: &str| message[key].as_str().unwrap_or_default();
        let mut commands = notify_command(std::env::consts::OS, text("title"), text("body"));
        pin(ctx, &mut commands);
        let seal = CallSeal {
            caller: Caller::System,
            resources: CallResources {
                commands,
                ..CallResources::default()
            },
            feature: Some(FeatureCall { usage: false }),
            ..CallSeal::default()
        };
        let target = (id, "notifier", "notifier.deliver");
        let work = self.asker.ask(ctx, target, message, NOTIFY_DEADLINE, seal);
        self.block(work)?["delivered"]
            .as_bool()
            .ok_or_else(|| refused("notifier returned an invalid delivery result"))
    }

    fn observe(&self, ctx: &Ctx, asks: Vec<(String, Value)>, wait: Duration) -> Vec<Option<Value>> {
        let until = Instant::now() + wait;
        let (calls, answers): (Vec<_>, Vec<_>) = asks
            .into_iter()
            .map(|ask| {
                let (tell, answer) = oneshot::channel();
                ((ask, tell), answer)
            })
            .unzip();
        let (asker, ctx) = (self.asker.clone(), ctx.clone());
        // One task, so the calls enter in order. It outlives this wait: as in TypeScript a call given
        // up on here still ends by its own deadline, and a plugin slow to start is up next time.
        self.runtime.spawn(async move {
            join_all(calls.into_iter().map(|((id, params), tell)| {
                let (asker, ctx) = (&asker, &ctx);
                async move {
                    let target = (id.as_str(), "observation", "observation.observe");
                    let seal = CallSeal::none(Caller::System);
                    let _ = tell.send(asker.ask(ctx, target, params, OBSERVE, seal).await.ok());
                }
            }))
            .await;
        });
        self.block(join_all(answers.into_iter().map(|answer| async move {
            timeout_at(until, answer).await.ok()?.ok()?
        })))
    }

    fn warn(&self, id: &str, line: &str) {
        self.asker.host.log_tagged(id, "warn", line);
    }
}

impl PluginConsumers {
    /// Run `work` on the host's runtime from a plain thread, so it works whichever thread asked.
    fn block<T: Send>(&self, work: impl Future<Output = T> + Send) -> T {
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.runtime.block_on(work))
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}

mod reading;
#[cfg(test)]
mod tests;
