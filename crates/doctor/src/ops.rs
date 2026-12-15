//! The native `doctor.run` operation.
use crate::{checks, env::DoctorEnv, model::Check, registry::Registry, store};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::Value;
use std::sync::Arc;

/// An executor session (a delegated task) may not read agent folders.
pub fn executor_session(ctx: &Ctx) -> bool {
    ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor")
        || ctx
            .env
            .get("PACER_WORK_GRANT")
            .is_some_and(|grant| !grant.is_empty())
}

/// The registry a service run uses: every check this crate owns, plus the test seam.
pub fn registry(ctx: &Ctx) -> Registry {
    let mut registry = checks::standard();
    seam(&mut registry, ctx);
    registry
}

#[cfg(feature = "test-seams")]
fn seam(registry: &mut Registry, ctx: &Ctx) {
    use crate::registry::DoctorCheck;
    use std::time::Duration;
    struct Hang(Duration);
    impl DoctorCheck for Hang {
        fn id(&self) -> &'static str {
            "Seam hang"
        }
        fn bound(&self) -> Duration {
            self.0
        }
        fn run(&self, _: &DoctorEnv) -> Vec<Check> {
            std::thread::sleep(Duration::from_secs(60));
            vec![]
        }
    }
    if let Some(ms) = ctx
        .env
        .get("PACER_TEST_DOCTOR_HANG_MS")
        .and_then(|v| v.parse::<u64>().ok())
    {
        registry.register(Hang(Duration::from_millis(ms)));
    }
}

#[cfg(not(feature = "test-seams"))]
fn seam(_: &mut Registry, _: &Ctx) {}

/// Runs the registry over `env` and returns the findings.
pub fn run_checks(registry: &Registry, env: Arc<DoctorEnv>) -> Vec<Check> {
    let executor = executor_session(&env.ctx);
    registry.run(&env, executor)
}

fn params_object(params: &Value) -> Result<(), CoreError> {
    let kind = match params {
        Value::Null | Value::Object(_) => return Ok(()),
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
    };
    Err(CoreError::new(
        Code::InvalidInput,
        format!("params: Invalid input: expected object, received {kind}"),
    ))
}

/// `doctor.run`: run every check, store the report and answer it.
pub async fn doctor_run(ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
    params_object(&params)?;
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || {
        let env = Arc::new(DoctorEnv::system(ctx.clone()));
        let found = run_checks(&registry(&ctx), Arc::clone(&env));
        let target = checks::planner_target(&env);
        let report = store::build_report(&ctx, &found, target)
            .map_err(|e| CoreError::new(Code::Internal, e))?;
        store::store(&ctx, &report).map_err(|e| CoreError::new(Code::Internal, e))?;
        Ok(report)
    })
    .await
    .map_err(|e| CoreError::new(Code::Internal, format!("doctor failed: {e}")))?
}

/// `notifications.health`: the Notifications check alone, as the check itself builds it. It reads
/// the pacer home and probes nothing else.
pub fn notifications_health(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    use crate::registry::DoctorCheck;
    Box::pin(async move {
        params_object(&params)?;
        let env = DoctorEnv::system(ctx.clone());
        let found = checks::notifications::Notifications.run(&env);
        found
            .first()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
            .ok_or_else(|| CoreError::new(Code::Internal, "the Notifications check found nothing"))
    })
}
