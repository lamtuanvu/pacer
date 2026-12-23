//! `deliverWithPlugins` (`src/notify/decide.ts`): every enabled notifier, in id order, until one says it
//! delivered the message. The bundled `pacer-notify` is [`OsNotifier`]; an installed one is asked through
//! the service's plugin host. A process with no such host has only the bundled one.
use crate::{
    notifier::{DELIVER_BOUND, Message, Notifier},
    notifier_os::OsNotifier,
};
use pacer_foundation::{Ctx, api::Code};
use pacer_plugin_ops::{
    consumers::{AskError, ConsumerPlugins, NOTIFY_DEADLINE, provider},
    extension::find_all,
};
use serde_json::json;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

const BUNDLED: &str = "pacer-notify";

/// The bundled OS notifier and every installed one.
#[derive(Default)]
pub struct PluginNotifier {
    os: OsNotifier,
    /// Installed notifiers that did not answer in time: not asked again in this pass, so one that hangs
    /// holds a pass up once, not once for each waiting notification.
    silent: Mutex<HashSet<String>>,
}

impl PluginNotifier {
    pub fn new(os: OsNotifier) -> Self {
        Self {
            os,
            silent: Mutex::default(),
        }
    }

    fn silent(&self) -> MutexGuard<'_, HashSet<String>> {
        self.silent.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `findAll("notifier")`, or `None` when the plugins cannot be listed.
fn notifiers(plugins: &Arc<dyn ConsumerPlugins>, ctx: &Ctx) -> Option<Vec<String>> {
    let entries = plugins.entries(ctx).ok()?;
    Some(find_all(&entries, "notifier", |_| true))
}

impl Notifier for PluginNotifier {
    fn deliver(&self, ctx: &Ctx, message: &Message) -> Result<bool, String> {
        let Some(plugins) = provider(&ctx.pacer_home) else {
            return self.os.deliver(ctx, message);
        };
        let Some(ids) = notifiers(&plugins, ctx) else {
            // It checks the same configuration itself, and shows nothing it cannot find switched on.
            plugins.warn(BUNDLED, "notifier discovery failed");
            return self.os.deliver(ctx, message);
        };
        for id in ids {
            let delivered = if id == BUNDLED {
                // A missing or failing command is "not delivered", not a failed call.
                self.os.deliver(ctx, message).unwrap_or(false)
            } else if self.silent().contains(&id) {
                false
            } else {
                let text = json!({"key": message.key, "title": message.title,
                    "body": message.body, "url": message.url});
                plugins.notify(ctx, &id, text).unwrap_or_else(|error| {
                    plugins.warn(&id, "notifier.deliver failed");
                    if matches!(&error, AskError::Pacer(e) if e.code == Code::PluginTimeout) {
                        self.silent().insert(id.clone());
                    }
                    false
                })
            };
            if delivered {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn begin_pass(&self) {
        self.silent().clear();
    }

    /// An installed notifier may show it even where the platform has no command.
    fn available(&self, ctx: &Ctx) -> bool {
        self.os.available(ctx)
            || provider(&ctx.pacer_home).is_some_and(|plugins| {
                notifiers(&plugins, ctx).is_none_or(|ids| ids.iter().any(|id| id != BUNDLED))
            })
    }

    /// Each one asked in turn has its own full time.
    fn bound(&self, ctx: &Ctx) -> Duration {
        let asked = provider(&ctx.pacer_home)
            .and_then(|plugins| notifiers(&plugins, ctx))
            .map_or(1, |ids| ids.len().max(1));
        DELIVER_BOUND + NOTIFY_DEADLINE * (asked as u32 - 1)
    }
}
