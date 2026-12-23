//! Work that may block its thread, on the service's async workers.
use std::future::{Future, poll_fn};
use tokio::runtime::{Handle, RuntimeFlavor};

/// Runs `future`, which may block its thread for a while (a file lock another process holds, a
/// child process). A worker that blocks can be the one that polls the runtime's timers and
/// sockets; nobody takes that over, and every request and loop stands still until it is back. So
/// the worker hands its duties on before each poll. A runtime with one thread has nobody to hand
/// them to: there the future runs as it is.
pub fn may_block<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let mut future = Box::pin(future);
    poll_fn(move |cx| {
        let hands_over = Handle::try_current()
            .is_ok_and(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread);
        if hands_over {
            tokio::task::block_in_place(|| future.as_mut().poll(cx))
        } else {
            future.as_mut().poll(cx)
        }
    })
}

/// `tokio::spawn` for such work.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(may_block(future))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The only worker blocks until a timer that this same runtime has to run.
    #[test]
    fn a_blocked_worker_does_not_stop_the_timers() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (tick, ticked) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = tick.send(());
        });
        let blocked = runtime.spawn(may_block(async move {
            ticked.recv_timeout(Duration::from_secs(10)).is_ok()
        }));
        assert!(runtime.block_on(blocked).unwrap());
    }

    #[tokio::test]
    async fn a_runtime_with_one_thread_runs_it_as_it_is() {
        assert_eq!(may_block(async { 7 }).await, 7);
    }
}
