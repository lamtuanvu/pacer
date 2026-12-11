//! The plugin operations' view of the registry: the `Runtime` and `MutationRuntime`
//! the operation handlers in `pacer-plugin-ops` already take, answered by the [`Host`]
//! in this process instead of by the TypeScript core.

use crate::host::{DEFAULT_CALL, Host};
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
};
use pacer_plugin_ops::{
    mutations::MutationRuntime,
    public::{Entry, Runtime},
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};

/// `diagnostic.ping` is a liveness check, not work.
const PING: Duration = Duration::from_secs(5);

/// One operation's runtime. Cheap: it borrows the host and remembers which plugins the
/// operation reset, so `changed` can clear their crash window once the grant is written.
pub struct NativeRuntime {
    host: Arc<Host>,
    resets: HashSet<String>,
}

impl NativeRuntime {
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            resets: HashSet::new(),
        }
    }

    fn call_op<'a>(
        &'a self,
        ctx: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        Box::pin(async move {
            let deadline = if method == "diagnostic.ping" {
                PING
            } else {
                DEFAULT_CALL
            };
            Ok(self.host.call(ctx, id, method, params, deadline).await?)
        })
    }
}

impl Runtime for NativeRuntime {
    fn refresh(&mut self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        self.host.snapshot(ctx)
    }

    fn call<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        self.call_op(ctx, id, method, params)
    }

    fn service_note(&self) -> Option<&'static str> {
        (!self.host.is_serving()).then_some("not running")
    }
}

impl MutationRuntime for NativeRuntime {
    fn refresh(&mut self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        self.host.snapshot(ctx)
    }

    fn call<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        self.call_op(ctx, id, method, params)
    }

    fn stop<'a>(&'a mut self, _: &'a Ctx, id: &'a str) -> OpFuture<'a> {
        Box::pin(async move {
            self.host.stop(id).await?;
            Ok(json!({}))
        })
    }

    fn reset(&mut self, id: &str) {
        self.resets.insert(id.to_owned());
    }

    fn changed<'a>(&'a mut self, _: &'a Ctx, id: &'a str, _invalidate: bool) -> OpFuture<'a> {
        let reset = self.resets.remove(id);
        Box::pin(async move {
            if reset {
                self.host.reset(id);
            }
            // No Core to tell: skill notes belong to the planner adapters (S4.4).
            Ok(json!({}))
        })
    }

    fn log(&mut self, _: &Ctx, id: &str, message: &str) {
        self.host.log_line(id, message);
    }
}
