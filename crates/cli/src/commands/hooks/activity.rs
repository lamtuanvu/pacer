//! Cleanup spans initialization, runtime construction, rebuild and runtime teardown.
use pacer_foundation::Ctx;

struct WorkerLock(Ctx);

impl Drop for WorkerLock {
    fn drop(&mut self) {
        // Detached workers inherit a token. Never fall back to PID ownership.
        if self.0.env.contains_key("PACER_ACTIVITY_LOCK_TOKEN") {
            pacer_status::activity::release_activity_lock(&self.0);
        }
    }
}

pub(super) fn run(ctx: Ctx) -> Result<serde_json::Value, String> {
    let lock = WorkerLock(ctx);
    #[cfg(feature = "test-seams")]
    initialize(&lock.0)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime
        .block_on(pacer_status::activity::rebuild_activity(&lock.0))
        .map_err(|e| e.to_string())
}

#[cfg(feature = "test-seams")]
fn initialize(ctx: &Ctx) -> Result<(), String> {
    if let Some(path) = ctx.env.get("PACER_TEST_ACTIVITY_STARTED") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{}", std::process::id());
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
    match ctx
        .env
        .get("PACER_TEST_ACTIVITY_FAILURE")
        .map(String::as_str)
    {
        Some("runtime-error") => Err("injected activity runtime initialization error".into()),
        Some("panic-init") => panic!("injected activity initialization panic"),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn cleanup_only_releases_the_inherited_token_even_while_unwinding() {
        for token in [None, Some("other"), Some("ours")] {
            let temp = tempfile::tempdir().unwrap();
            let mut ctx = Ctx::with(
                temp.path().into(),
                temp.path().into(),
                Default::default(),
                1.0,
            );
            if let Some(token) = token {
                ctx.env
                    .insert("PACER_ACTIVITY_LOCK_TOKEN".into(), token.into());
            }
            let path = temp.path().join("activity.lock");
            let bytes = json!({"at":1,"pid":std::process::id(),"token":"ours"}).to_string();
            std::fs::write(&path, &bytes).unwrap();
            let result = std::panic::catch_unwind(|| {
                let _lock = WorkerLock(ctx);
                panic!("worker unwinding");
            });
            assert!(result.is_err());
            if token == Some("ours") {
                assert!(!path.exists());
            } else {
                assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn cleanup_rechecks_token_after_the_lock_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = Ctx::with(
            temp.path().into(),
            temp.path().into(),
            Default::default(),
            1.0,
        );
        ctx.env
            .insert("PACER_ACTIVITY_LOCK_TOKEN".into(), "ours".into());
        let path = temp.path().join("activity.lock");
        std::fs::write(&path, json!({"token":"ours"}).to_string()).unwrap();
        let lock = WorkerLock(ctx);
        let replacement = json!({"token":"new-worker","pid":std::process::id()}).to_string();
        std::fs::write(&path, &replacement).unwrap();
        drop(lock);
        assert_eq!(std::fs::read_to_string(path).unwrap(), replacement);
    }
}
