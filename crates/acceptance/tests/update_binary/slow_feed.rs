//! A loopback-only delayed feed. Drop stops and joins its owned server thread.
use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

struct SlowFeed {
    base: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl SlowFeed {
    fn new(root: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                // macOS can inherit the listener's nonblocking mode on accept.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                while request.len() < 8192 && !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                }
                // A caller may probe TCP or abandon a connection before sending HTTP.
                if !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    continue;
                }
                let text = String::from_utf8_lossy(&request);
                let Some(path) = text.split_whitespace().nth(1) else {
                    continue;
                };
                if path == "/latest.json" {
                    let until = std::time::Instant::now() + Duration::from_millis(3300);
                    while std::time::Instant::now() < until && !stopped.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let Ok(bytes) = fs::read(root.join(path.trim_start_matches('/'))) else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(&bytes);
            }
        });
        Self {
            base,
            stop,
            thread: Some(thread),
        }
    }
}
impl Drop for SlowFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn delayed_feed_cli_check_times_out_but_cli_apply_succeeds() {
    let (mut sb, target, _) = world();
    let bytes = body(&sb, VERSION);
    feed(&sb, &bytes, "");
    let server = SlowFeed::new(sb.scratch("feed"));
    sb.set_env("PACER_RELEASE_BASE", &server.base);
    let check = sb.cli(&["update", "--check", "--json"]);
    assert!(check.stdout.contains("update check timed out"), "{check:?}");
    let apply = sb.cli(&["update", "--no-restart", "--no-reinstall"]);
    assert_eq!(apply.code, 0, "{apply:?}");
    assert_eq!(fs::read(target).unwrap(), bytes);
}

#[test]
fn delayed_feed_api_apply_succeeds() {
    let (mut sb, target, _) = world();
    let bytes = body(&sb, VERSION);
    feed(&sb, &bytes, "");
    let server = SlowFeed::new(sb.scratch("feed"));
    sb.set_env("PACER_RELEASE_BASE", &server.base);
    let service = sb.serve();
    let j = start(&sb, &service);
    let _owned = own(&sb, &j);
    let final_job = await_job(&sb, &service, j["id"].as_str().unwrap());
    assert_eq!(final_job["state"], "passed", "{final_job}");
    assert_eq!(fs::read(target).unwrap(), bytes);
}
