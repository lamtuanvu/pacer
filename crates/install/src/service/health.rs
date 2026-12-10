//! The service's `/health` answer: `X-Pacer: 1` and a body `{ok, pid}` where `pid` is the
//! process that answers (the manager's pid when the job is the one serving).
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    pub ok: bool,
    pub pid: Option<u32>,
}

const MAX_REPLY: usize = 64 * 1024;

/// `GET http://127.0.0.1:<port>/health` within `timeout`. Any failure reads as not healthy.
pub fn probe(port: u16, timeout: Duration) -> Health {
    fetch(port, timeout).unwrap_or_default()
}

fn fetch(port: u16, timeout: Duration) -> Option<Health> {
    let timeout = timeout.max(Duration::from_millis(1));
    let mut stream =
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    // The service refuses a `Host` without its own port (DNS rebinding guard).
    let request =
        format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    // Read until the reply is complete: a server that keeps the connection open sends no EOF.
    while raw.len() < MAX_REPLY && !complete(&raw) {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) if !raw.is_empty() => break,
            Err(_) => return None,
        }
    }
    parse(&raw)
}

/// The head is in and the body is as long as `Content-Length` says, or ends the chunks.
fn complete(raw: &[u8]) -> bool {
    let text = String::from_utf8_lossy(raw);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    if let Some(length) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        return body.len() >= length;
    }
    if header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        return body.ends_with("0\r\n\r\n");
    }
    false
}

fn parse(raw: &[u8]) -> Option<Health> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.lines();
    let status = lines.next()?;
    if status.split_whitespace().nth(1) != Some("200") {
        return Some(Health::default());
    }
    let mut pacer = false;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        pacer |= name == "x-pacer" && value == "1";
        chunked |= name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked");
    }
    if !pacer {
        return Some(Health::default());
    }
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_owned()
    };
    let value: Value = serde_json::from_str(body.trim()).ok()?;
    let pid = value["pid"]
        .as_u64()
        .filter(|p| *p > 0)
        .and_then(|p| u32::try_from(p).ok());
    Some(Health {
        ok: value["ok"] == Value::Bool(true) && pid.is_some(),
        pid,
    })
}

/// The data of a `Transfer-Encoding: chunked` body.
fn dechunk(body: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let (size, tail) = rest.split_once("\r\n")?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        if size == 0 {
            return Some(out);
        }
        out.push_str(tail.get(..size)?);
        rest = tail.get(size..)?.strip_prefix("\r\n")?;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn reply(headers: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n{body}").into_bytes()
    }

    #[test]
    fn a_pacer_health_body_gives_the_pid() {
        let raw = reply(
            "x-pacer: 1\r\ncontent-length: 20",
            r#"{"ok":true,"pid":42}"#,
        );
        assert_eq!(
            parse(&raw),
            Some(Health {
                ok: true,
                pid: Some(42)
            })
        );
    }

    #[test]
    fn a_reply_without_the_pacer_header_or_a_pid_is_not_healthy() {
        assert_eq!(
            parse(&reply("content-length: 20", r#"{"ok":true,"pid":42}"#)),
            Some(Health::default())
        );
        let no_pid = parse(&reply("X-Pacer: 1", r#"{"ok":true}"#)).unwrap();
        assert!(!no_pid.ok);
        let failing =
            b"HTTP/1.1 503 Service Unavailable\r\nx-pacer: 1\r\n\r\n{\"ok\":false,\"pid\":7}";
        assert_eq!(parse(failing), Some(Health::default()));
    }

    #[test]
    fn a_chunked_body_is_read() {
        let raw = reply(
            "X-Pacer: 1\r\nTransfer-Encoding: chunked",
            "14\r\n{\"ok\":true,\"pid\":42}\r\n0\r\n\r\n",
        );
        assert_eq!(parse(&raw).unwrap().pid, Some(42));
    }

    #[test]
    fn a_server_that_keeps_the_connection_open_is_read_without_waiting_for_it_to_close() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = stream.read(&mut request);
            let body = r#"{"ok":true,"pid":9}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nx-pacer: 1\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            std::thread::sleep(Duration::from_secs(5));
        });
        let started = std::time::Instant::now();
        let health = probe(port, Duration::from_secs(3));
        assert_eq!(health.pid, Some(9));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn nothing_listening_is_not_healthy() {
        // Port 1 is reserved and refuses at once.
        assert_eq!(probe(1, Duration::from_millis(200)), Health::default());
    }
}
