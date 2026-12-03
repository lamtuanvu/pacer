//! Bounded PTY output queue. The reader thread blocks when the queue is full, so the
//! kernel PTY buffer applies backpressure to a fast child instead of host memory growing.
use std::io::Read;

/// Chunks queued between the PTY reader thread and the host loop (32 x 16 KiB = 512 KiB).
pub(crate) const PTY_QUEUE_CHUNKS: usize = 32;
const READ_CHUNK_BYTES: usize = 16_384;

/// Spawn a thread that copies `reader` into a bounded channel. The channel closes on EOF,
/// on a read error, or when the receiver is dropped.
pub(crate) fn spawn_pty_reader<R>(mut reader: R) -> tokio::sync::mpsc::Receiver<Vec<u8>>
where
    R: Read + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(PTY_QUEUE_CHUNKS);
    std::thread::spawn(move || {
        let mut buf = [0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Never reaches EOF and counts how many reads the consumer has pulled from it.
    struct Endless(Arc<AtomicUsize>);

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.fetch_add(1, Ordering::SeqCst);
            buf.fill(b'x');
            Ok(buf.len())
        }
    }

    #[test]
    fn flood_stalls_reader_at_queue_bound() {
        let reads = Arc::new(AtomicUsize::new(0));
        let mut rx = spawn_pty_reader(Endless(Arc::clone(&reads)));

        std::thread::sleep(Duration::from_millis(200));
        // Queue holds PTY_QUEUE_CHUNKS; the reader may hold one more chunk while blocked on send.
        let settled = reads.load(Ordering::SeqCst);
        assert!(
            settled >= PTY_QUEUE_CHUNKS,
            "reader made no progress: {settled}"
        );
        assert!(
            settled <= PTY_QUEUE_CHUNKS + 1,
            "unbounded queue: {settled} reads with no consumer"
        );

        // Draining one chunk frees one slot; the reader makes at most one more read.
        assert!(rx.blocking_recv().is_some());
        std::thread::sleep(Duration::from_millis(100));
        let after = reads.load(Ordering::SeqCst);
        assert!(
            after <= settled + 1,
            "one recv let {} reads through",
            after - settled
        );
    }

    #[test]
    fn eof_closes_the_queue() {
        let mut rx = spawn_pty_reader(std::io::empty());
        assert!(rx.blocking_recv().is_none());
    }
}
