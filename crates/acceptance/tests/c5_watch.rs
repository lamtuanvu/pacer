#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

struct DelayedService {
    port: u16,
    requested: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl DelayedService {
    fn new(delay_log: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let (tx, requested) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let delayed = path.ends_with(if delay_log { "task.log" } else { "task.get" });
                if delayed {
                    let _ = tx.send(());
                    let deadline = Instant::now() + Duration::from_secs(4);
                    while Instant::now() < deadline && !stopped.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let body = if path == "/health" {
                    json!({})
                } else if path == "/v3/hello" {
                    json!({"protocol":"3.0.0","ops":["task.get","task.log"]})
                } else if path.ends_with("task.get") {
                    json!({"result":{"id":"task","state":"done"}})
                } else {
                    json!({"result":{"stdout":"","stderr":"","next":{"stdout":0,"stderr":0}}})
                }
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nX-Pacer: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            port,
            requested,
            stop,
            thread: Some(thread),
        }
    }
    fn configure(&self, sb: &mut Sandbox) {
        let token = sb.pacer_home().join("token");
        std::fs::write(&token, "c5-private-token").unwrap();
        std::fs::set_permissions(token, std::fs::Permissions::from_mode(0o600)).unwrap();
        sb.set_env("PACER_PORT", &self.port.to_string());
    }
}
impl Drop for DelayedService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn timeout_cancels_task_get_and_final_log_drain() {
    for delay_log in [false, true] {
        let mut sb = Sandbox::new(Opts::core_off());
        let service = DelayedService::new(delay_log);
        service.configure(&mut sb);
        let before = Instant::now();
        let out = sb.cli(&["watch", "task", "--timeout", "1", "--json"]);
        assert_eq!(out.code, 2, "{out:?}");
        assert!(before.elapsed() < Duration::from_secs(2), "{out:?}");
        let events: Vec<Value> = out
            .stdout
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(events.last().unwrap()["type"], "timeout", "{out:?}");
        assert!(
            !events
                .iter()
                .any(|e| e["type"] == "settled" || e["type"] == "error")
        );
    }
}

#[test]
fn sigint_cancels_an_inflight_observation_promptly() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    for delay_log in [false, true] {
        let mut sb = Sandbox::new(Opts::core_off());
        let service = DelayedService::new(delay_log);
        service.configure(&mut sb);
        let mut child = sb.stream_cli(&["watch", "task", "--json"]);
        service
            .requested
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let before = Instant::now();
        kill(Pid::from_raw(child.pid() as i32), Signal::SIGINT).unwrap();
        let event = loop {
            let event = child
                .read(Duration::from_secs(2))
                .unwrap_or_else(|| panic!("interrupt must wake observation"));
            if event["type"] != "state" {
                break event;
            }
        };
        assert_eq!(event["type"], "interrupted", "{event}");
        assert_eq!(child.finish(), Some(130));
        assert!(before.elapsed() < Duration::from_secs(2));
    }
}
