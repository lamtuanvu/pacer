//! A `pacer api --stdio` session driven line by line.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout},
    sync::mpsc,
    time::Duration,
};

pub struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next_id: u64,
    graceful: bool,
}

impl Rpc {
    pub(crate) fn new(mut child: Child) -> Self {
        let stdin = child.stdin.take();
        let stdout: ChildStdout = child
            .stdout
            .take()
            .unwrap_or_else(|| panic!("api --stdio has no stdout pipe"));
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            next_id: 1,
            graceful: false,
        }
    }

    pub(crate) fn session(child: Child) -> Self {
        let mut rpc = Self::new(child);
        rpc.graceful = true;
        rpc
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Writes a fragment of stdin, for protocols with split JSON input lines.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        let input = self
            .stdin
            .as_mut()
            .unwrap_or_else(|| panic!("stdin is closed"));
        input
            .write_all(bytes)
            .and_then(|()| input.flush())
            .unwrap_or_else(|e| panic!("cannot write stdin: {e}"));
    }

    /// Writes one raw line (a newline is added).
    pub fn send_line(&mut self, line: &str) {
        let stdin = self
            .stdin
            .as_mut()
            .unwrap_or_else(|| panic!("stdin is closed"));
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .unwrap_or_else(|error| panic!("cannot write to api --stdio: {error}"));
    }

    /// The next stdout wire line, or `None` after `timeout`.
    pub fn read_line(&mut self, timeout: Duration) -> Option<String> {
        self.lines.recv_timeout(timeout).ok()
    }

    /// The next stdout line parsed as JSON, or `None` after `timeout`.
    pub fn read(&mut self, timeout: Duration) -> Option<Value> {
        let line = self.read_line(timeout)?;
        Some(
            serde_json::from_str(&line).unwrap_or_else(|error| {
                panic!("api --stdio wrote a non-JSON line ({error}): {line}")
            }),
        )
    }

    /// One JSON-RPC request; returns the whole response object (`result` or `error`).
    /// Lines for other ids (notifications) are skipped.
    pub fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
        );
        loop {
            let reply = self
                .read(Duration::from_secs(30))
                .unwrap_or_else(|| panic!("no reply to {method} within 30 s"));
            if reply["id"] == json!(id) {
                return reply;
            }
        }
    }

    /// Closes stdin and waits for the session to end; returns its exit code.
    pub fn finish(mut self) -> Option<i32> {
        drop(self.stdin.take());
        let code = self.child.wait().ok().and_then(|status| status.code());
        // The leader is reaped: its pid may be reused, so the group is no longer ours to signal.
        crate::sandbox::release_group(self.child.id());
        code
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        if self.graceful {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(self.child.id() as i32),
                nix::sys::signal::Signal::SIGTERM,
            );
            let until = std::time::Instant::now() + Duration::from_secs(6);
            while std::time::Instant::now() < until {
                if self.child.try_wait().ok().flatten().is_some() {
                    crate::sandbox::release_group(self.child.id());
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        crate::sandbox::kill_group(&mut self.child);
    }
}
