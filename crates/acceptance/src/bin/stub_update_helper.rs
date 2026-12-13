//! A fake desktop update helper for the S4.11 scenarios (`--ota-pipe` side of
//! `ota/helper.rs`). It reads the bootstrap and one command from stdin and answers on stdout:
//! - `check`: fetches the release feed from `$PACER_HOME/stub-feed` (an address on 127.0.0.1
//!   the scenario serves; never a real host) and answers `checked` with its candidate;
//! - `download`: reports progress and `downloaded` for the commanded candidate;
//! - `install`: sends `prepared` without writing any journal, so a correct service must refuse
//!   to authorise it.
//!
//! It is never installed or signed; the scenario copies it into a temporary fixture bundle.
use serde_json::{Value, json};
use std::io::{Read, Write};

fn read(input: &mut impl Read) -> Option<Value> {
    let mut length = [0_u8; 4];
    input.read_exact(&mut length).ok()?;
    let mut body = vec![0_u8; u32::from_be_bytes(length) as usize];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn write(output: &mut impl Write, value: &Value) -> Option<()> {
    let bytes = serde_json::to_vec(value).ok()?;
    output
        .write_all(&u32::try_from(bytes.len()).ok()?.to_be_bytes())
        .ok()?;
    output.write_all(&bytes).ok()?;
    output.flush().ok()
}

fn reply(command: &Value, sequence: u64, extra: Value) -> Value {
    let mut value = json!({});
    for key in [
        "schema",
        "commandId",
        "installationId",
        "transactionId",
        "revision",
        "nonce",
    ] {
        value[key] = command[key].clone();
    }
    value["sequence"] = json!(sequence);
    if let (Some(object), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        object.extend(extra.clone());
    }
    value
}

/// `GET /feed.json` over plain HTTP from a loopback address.
fn feed(address: &str) -> Option<Value> {
    if !address.starts_with("127.0.0.1:") {
        return None;
    }
    let mut stream = std::net::TcpStream::connect(address).ok()?;
    stream
        .write_all(b"GET /feed.json HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
        .ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    let (_, body) = text.split_once("\r\n\r\n")?;
    serde_json::from_str(body).ok()
}

fn main() {
    std::process::exit(run().unwrap_or(3));
}

fn run() -> Option<i32> {
    let home = std::path::PathBuf::from(std::env::var_os("PACER_HOME")?);
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let _bootstrap = read(&mut input)?;
    let command = read(&mut input)?;
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    let hello =
        json!({"kind":"hello","version":"1.0.0","bundleId":"dev.pacer.desktop","arch":arch});
    write(&mut output, &reply(&command, 0, hello))?;
    match command["command"].as_str()? {
        "check" => {
            let address = std::fs::read_to_string(home.join("stub-feed")).ok()?;
            let candidate = feed(address.trim())?;
            write(
                &mut output,
                &reply(&command, 1, json!({"kind":"checked","candidate":candidate})),
            )?;
        }
        "download" => {
            let progress = json!({"kind":"progress","downloadedBytes":5,"totalBytes":10});
            write(&mut output, &reply(&command, 1, progress))?;
            let done = json!({"kind":"downloaded","candidate":command["candidate"],"downloadedBytes":10,"totalBytes":10});
            write(&mut output, &reply(&command, 2, done))?;
        }
        "install" => {
            let prepared = json!({"kind":"prepared","reservationId":command["transactionId"],"journalSha256":"b".repeat(64)});
            write(&mut output, &reply(&command, 1, prepared))?;
            // A correct service refuses: no authorisation ever arrives.
            return Some(if read(&mut input).is_some() { 5 } else { 1 });
        }
        _ => return Some(4),
    }
    Some(0)
}
