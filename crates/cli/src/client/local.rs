//! In-process mode: the same native operation registry the service uses, with no service and no
//! TypeScript core. An operation only the core answers is reported as not served here.
use super::Hello;
use crate::{env::CliEnv, error::CliError};
use pacer_foundation::{Ctx, api::Code};
use serde_json::Value;

pub fn hello() -> Hello {
    let registry = pacer_server::native::service_registry("");
    Hello {
        protocol: "3.0.0".into(),
        ops: registry.names().into_iter().map(str::to_owned).collect(),
    }
}

pub fn call(env: &CliEnv, op: &str, params: Value) -> Result<Value, CliError> {
    let registry = pacer_server::native::service_registry("");
    let Some(native) = registry.get(op) else {
        return Err(CliError::from(registry.unknown_op(op, &[]))
            .hint("This operation is answered by a running service; start pacer serve"));
    };
    let ctx = Ctx::with(
        env.home.clone(),
        env.pacer_home.clone(),
        env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| CliError::new(Code::Internal, "Service request failed"))?;
    runtime
        .block_on((native.call)(&ctx, params))
        .map_err(CliError::from)
}
