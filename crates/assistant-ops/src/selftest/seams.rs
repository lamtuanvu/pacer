//! File gates for deterministic cancellation of the actual canary future. Test builds only.
use pacer_foundation::{Ctx, api::CoreError};
use std::{
    fs,
    future::Future,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) fn before_prepare(ctx: &Ctx) -> Result<(), CoreError> {
    let Some(gate) = ctx.env.get("PACER_SELFTEST_PREPARE_GATE").map(Path::new) else {
        return Ok(());
    };
    fs::write(gate.join("entered"), "").map_err(|_| super::error("Cannot enter test gate."))?;
    let until = Instant::now() + Duration::from_secs(15);
    while !gate.join("release").exists() {
        if Instant::now() >= until {
            return Err(super::error("Test preparation gate timed out."));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

pub(super) async fn cancellable<T>(
    ctx: &Ctx,
    future: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let Some(path) = ctx.env.get("PACER_SELFTEST_CANCEL_FILE").map(Path::new) else {
        return future.await;
    };
    tokio::select! {
        biased;
        () = async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => Err("Test cancelled the canary future.".into()),
        result = future => result,
    }
}
