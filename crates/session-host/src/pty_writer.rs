//! PTY input queue. Writes to the PTY master run on a dedicated thread, never on the async host
//! loop or under the state lock. A child that stops reading its input (and so blocks writing its
//! output) must not stall the loop that drains that output: the output reader is bounded, so the
//! two would otherwise deadlock.
use std::io::Write;
use std::sync::mpsc::{self, SyncSender, TrySendError};

/// Queued input writes before new bytes are dropped (256 chunks).
pub(crate) const PTY_INPUT_CHUNKS: usize = 256;

/// Move `writer` onto its own thread and return the queue that feeds it. The thread exits when
/// every sender is dropped, and then drops `writer` (on that thread, never on the host loop).
pub(crate) fn spawn_pty_writer(mut writer: Box<dyn Write + Send>) -> SyncSender<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(PTY_INPUT_CHUNKS);
    std::thread::spawn(move || {
        while let Ok(bytes) = rx.recv() {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    tx
}

/// Queue `bytes` for the child without blocking. Returns false when the queue is full or the
/// writer is gone; the bytes are then dropped.
pub(crate) fn queue_input(tx: &SyncSender<Vec<u8>>, bytes: &[u8]) -> bool {
    match tx.try_send(bytes.to_vec()) {
        Ok(()) => true,
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A writer whose first write blocks until the test drops the sender, like a PTY whose child
    /// has stopped reading its input.
    struct Stuck(mpsc::Receiver<()>);

    impl Write for Stuck {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn queue_never_blocks_the_caller_when_the_writer_is_stuck() {
        let (release, gate) = mpsc::channel::<()>();
        let tx = spawn_pty_writer(Box::new(Stuck(gate)));

        let started = Instant::now();
        let mut accepted = 0usize;
        for _ in 0..(PTY_INPUT_CHUNKS * 3) {
            if queue_input(&tx, b"\x1b]11;rgb:0000/0000/0000\x07") {
                accepted += 1;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "queue_input blocked on a stuck writer"
        );
        assert!(
            accepted <= PTY_INPUT_CHUNKS + 1,
            "queue grew past its bound: {accepted}"
        );
        assert!(
            accepted < PTY_INPUT_CHUNKS * 3,
            "a full queue must drop input"
        );

        drop(release);
        drop(tx);
    }
}
