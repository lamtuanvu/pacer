//! A fake desktop for the S4.11 scenarios: it connects to the service's native socket (the
//! path is its first argument), says hello as a desktop of version 1.0.0, declares itself
//! ready, writes the installation id the service bound it to into the file named by its second
//! argument, then keeps the session alive with heartbeats and acknowledges effects until it is
//! killed or the service closes the socket. It is never installed or signed; the scenario
//! copies it into a temporary fixture bundle as `Contents/MacOS/pacer`.
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

fn write(stream: &mut UnixStream, value: &Value) -> Option<()> {
    let bytes = serde_json::to_vec(value).ok()?;
    let length = u32::try_from(bytes.len()).ok()?;
    stream.write_all(&length.to_be_bytes()).ok()?;
    stream.write_all(&bytes).ok()
}

/// One frame; `Err` on a read timeout, `Ok(None)` when the service closed the socket.
fn read(stream: &mut UnixStream) -> Result<Option<Value>, ()> {
    let mut length = [0_u8; 4];
    match stream.read_exact(&mut length) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Err(());
        }
        Err(_) => return Ok(None),
    }
    let mut body = vec![0_u8; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut body).map_err(|_| ())?;
    Ok(serde_json::from_slice(&body).ok())
}

fn main() {
    std::process::exit(run().unwrap_or(2));
}

fn run() -> Option<i32> {
    let path = std::env::args().nth(1)?;
    let mut stream = UnixStream::connect(path).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .ok()?;
    let challenge = read(&mut stream).ok()??;
    let hello = json!({"schema":1,"kind":"hello","role":"desktop","version":"1.0.0","nonce":"d".repeat(64),"challenge":challenge["nonce"]});
    write(&mut stream, &hello)?;
    let registered = read(&mut stream).ok()??;
    if registered["kind"] != "registered" {
        return Some(3);
    }
    let session = registered["sessionId"].clone();
    let id = registered["installation"]["id"].as_str()?;
    std::fs::write(std::env::args().nth(2)?, id).ok()?;
    let mut sequence = 1_u64;
    let ready = json!({"schema":1,"kind":"desktop-ready","sessionId":session,"sequence":sequence,"validStateRead":true,"protocol":3,"serviceVersion":challenge["version"],"proof":null});
    write(&mut stream, &ready)?;
    if read(&mut stream).ok()??["kind"] != "ready" {
        return Some(4);
    }
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    loop {
        match read(&mut stream) {
            Ok(None) => return Some(0),
            Ok(Some(frame)) => {
                if let Some(effect) = frame["effectId"]
                    .as_str()
                    .filter(|_| frame.get("kind").is_some_and(|k| k != "effect-accepted"))
                {
                    sequence += 1;
                    let ack = json!({"schema":1,"kind":"effect-ack","sessionId":session,"sequence":sequence,"effectId":effect});
                    write(&mut stream, &ack)?;
                }
            }
            Err(()) => {
                sequence += 1;
                let beat =
                    json!({"schema":1,"kind":"heartbeat","sessionId":session,"sequence":sequence});
                write(&mut stream, &beat)?;
            }
        }
    }
}
