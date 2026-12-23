//! A minimal HTTP/1.1 client over `std::net`, enough for `/v3` and SSE on loopback.
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

/// A complete (non-streaming) HTTP reply.
#[derive(Debug)]
pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body exactly as received.
    pub bytes: Vec<u8>,
}

impl HttpReply {
    /// The body as JSON; panics with the body text when it is not JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|error| panic!("reply is not JSON ({error}): {}", self.body))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn request_bytes(
    (method, path, port, token): (&str, &str, u16, &str),
    extra: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Vec<u8> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\nAccept: */*\r\n"
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(body) = body {
        out.extend_from_slice(body);
    }
    out
}

/// `what` names the request (method and path) in every failure.
fn read_head(reader: &mut BufReader<TcpStream>, what: &str) -> (u16, Vec<(String, String)>) {
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .unwrap_or_else(|error| panic!("{what}: no HTTP status line: {error}"));
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("{what}: bad HTTP status line: {status_line:?}"));
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|error| panic!("{what}: bad HTTP header: {error}"));
        let line = line.trim_end();
        if line.is_empty() {
            return (status, headers);
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
}

fn connect(port: u16, timeout: Duration, what: &str) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .unwrap_or_else(|error| panic!("{what}: cannot connect to 127.0.0.1:{port}: {error}"));
    stream
        .set_read_timeout(Some(timeout))
        .unwrap_or_else(|error| panic!("{what}: cannot set a read timeout: {error}"));
    stream
}

/// One request, read to the end of the connection (`Connection: close`; chunked bodies are decoded).
pub(crate) fn send(
    method: &str,
    path: &str,
    port: u16,
    token: &str,
    body: Option<&str>,
) -> HttpReply {
    let json = [("Content-Type", "application/json")];
    let extra: &[(&str, &str)] = if body.is_some() { &json } else { &[] };
    send_with((method, path, port, token), extra, body.map(str::as_bytes))
}

/// How long a reply may take. Longer than any wait of the product (a takeover waits 30 s for its
/// attempt to stop), so a slow answer is seen as the answer it is.
const REPLY_WITHIN: Duration = Duration::from_secs(60);

/// One request with extra headers and a binary body.
pub(crate) fn send_with(
    target: (&str, &str, u16, &str),
    extra: &[(&str, &str)],
    body: Option<&[u8]>,
) -> HttpReply {
    let what = format!("{} {}", target.0, target.1);
    let mut stream = connect(target.2, REPLY_WITHIN, &what);
    stream
        .write_all(&request_bytes(target, extra, body))
        .unwrap_or_else(|error| panic!("{what}: cannot send the request: {error}"));
    let mut reader = BufReader::new(stream);
    let (status, headers) = read_head(&mut reader, &what);
    let mut raw = Vec::new();
    reader
        .read_to_end(&mut raw)
        .unwrap_or_else(|error| panic!("{what}: cannot read the reply body: {error}"));
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    let raw = if chunked { dechunk(&raw) } else { raw };
    HttpReply {
        status,
        headers,
        body: String::from_utf8_lossy(&raw).into_owned(),
        bytes: raw,
    }
}

fn dechunk(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = raw;
    loop {
        let Some(end) = rest.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size = std::str::from_utf8(&rest[..end])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next().unwrap_or("").trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || rest.len() < end + 2 + size {
            return out;
        }
        out.extend_from_slice(&rest[end + 2..end + 2 + size]);
        rest = rest.get(end + 2 + size + 2..).unwrap_or(&[]);
    }
}

/// One server-sent event: its `id`, `event` name and `data` payload (all empty when absent).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    pub id: String,
    pub event: String,
    pub data: String,
}

/// An open `text/event-stream` response.
pub struct SseReader {
    reader: BufReader<TcpStream>,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl SseReader {
    pub(crate) fn open(port: u16, token: &str, path: &str) -> Self {
        let what = format!("GET {path}");
        let mut stream = connect(port, Duration::from_secs(5), &what);
        stream
            .write_all(&request_bytes(("GET", path, port, token), &[], None))
            .unwrap_or_else(|error| panic!("{what}: cannot open the event stream: {error}"));
        let mut reader = BufReader::new(stream);
        let (status, headers) = read_head(&mut reader, &what);
        Self {
            reader,
            status,
            headers,
        }
    }

    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
    }

    /// The next complete event (comments and keepalives skipped), or `None` on timeout or end
    /// of stream.
    pub fn next_event(&mut self, timeout: Duration) -> Option<SseEvent> {
        self.reader.get_ref().set_read_timeout(Some(timeout)).ok()?;
        let mut event = SseEvent::default();
        let mut started = false;
        loop {
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
            let line = line.trim_end();
            if line.is_empty() {
                if started {
                    return Some(event);
                }
                continue;
            }
            if let Some(id) = line.strip_prefix("id:") {
                event.id = id.trim_start().to_owned();
                started = true;
            } else if let Some(name) = line.strip_prefix("event:") {
                event.event = name.trim_start().to_owned();
                started = true;
            } else if let Some(data) = line.strip_prefix("data:") {
                event.data = data.trim_start().to_owned();
                started = true;
            }
        }
    }

    /// The next `data:` payload, or `None` on timeout or end of stream.
    pub fn next_data(&mut self, timeout: Duration) -> Option<String> {
        self.reader.get_ref().set_read_timeout(Some(timeout)).ok()?;
        loop {
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if let Some(data) = line.trim_end().strip_prefix("data:") {
                        return Some(data.trim_start().to_owned());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn failure(action: impl FnOnce() + std::panic::UnwindSafe) -> String {
        let panic = std::panic::catch_unwind(action).expect_err("the request fails");
        *panic.downcast::<String>().expect("a message")
    }

    #[test]
    fn a_failed_request_is_named() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("an address").port();
        // Accepted by the kernel and never answered: the read times out.
        let why = failure(move || {
            let what = "POST /v3/ops/plugin.enable";
            let stream = connect(port, Duration::from_millis(50), what);
            read_head(&mut BufReader::new(stream), what);
        });
        assert!(
            why.starts_with("POST /v3/ops/plugin.enable: no HTTP status line"),
            "{why}"
        );
        // Closed without a reply: the public door names the request too.
        let closed = std::thread::spawn(move || drop(listener));
        closed.join().expect("closed");
        let why = failure(move || {
            send("GET", "/health", port, "secret", None);
        });
        assert!(why.starts_with("GET /health: "), "{why}");
        assert!(!why.contains("secret"), "{why}");
    }
}
