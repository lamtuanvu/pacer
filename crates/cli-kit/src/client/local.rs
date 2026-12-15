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
    if op == "question.convert_prompt" {
        return Err(CliError::new(
            Code::Unavailable,
            "question.convert_prompt is unavailable: prompt conversion was dropped; use pacer ask to record a question",
        ));
    }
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
    if let Some(error) = pacer_server::native::service_route::refuse_unasked(&ctx, op, &params) {
        return Err(CliError::from(error));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| CliError::new(Code::Internal, "Service request failed"))?;
    runtime
        .block_on((native.call)(&ctx, params))
        .map_err(CliError::from)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn dropped_conversion_is_typed_unavailable_without_creating_state() {
        let dir = tempfile::tempdir().unwrap();
        let env = CliEnv::from_vars(std::collections::HashMap::from([
            ("HOME".into(), dir.path().display().to_string()),
            ("PACER_HOME".into(), dir.path().display().to_string()),
            ("PACER_LOGIN_ENV".into(), "off".into()),
        ]));
        let error = call(
            &env,
            "question.convert_prompt",
            serde_json::json!({"id":"missing"}),
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Unavailable);
        assert!(error.message.contains("conversion was dropped"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
