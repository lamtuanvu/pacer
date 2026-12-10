//! `pacer-fake-core`: stands in for the TypeScript core in core-on scenarios.
//!
//! `serve --internal` announces a loopback listener and answers every request
//! with `{"result":{"forwarded":true,"core":"fake","path":...}}`; `api --stdio`
//! answers every request line the same way. It exists to prove that a
//! core-on door still forwards; it implements no operation.
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::net::TcpListener;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--pacer-component-descriptor") {
        println!("{}", json!({"schemaVersion":1,"role":"fake-core"}));
        return;
    }
    if args.first().is_some_and(|a| a == "api") {
        stdio();
    } else {
        serve();
    }
}

fn stdio() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = request.get("id") else {
            continue;
        };
        // The door's private plugin requests get a well-formed envelope: this core owns no
        // plugin processes, so the snapshot is empty and any plugin call fails as unavailable.
        let result = if request["method"] == "_internal.plugins" {
            if request["params"]["request"]["kind"] == "snapshot" {
                json!({"entries":[],"value":null})
            } else {
                json!({"entries":[],"error":{"code":"unavailable","message":"the fake core runs no plugins"}})
            }
        } else {
            json!({"forwarded":true,"core":"fake","method":request["method"]})
        };
        let reply = json!({"jsonrpc":"2.0","id":id,"result":result});
        let _ = writeln!(stdout, "{reply}");
        let _ = stdout.flush();
    }
}

fn serve() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .unwrap_or_else(|error| panic!("fake core cannot bind: {error}"));
    let port = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("fake core has no address: {error}"))
        .port();
    println!("{}", json!({"internal":{"port":port}}));
    let _ = std::io::stdout().flush();
    // The door writes a secrets frame on stdin; keep it drained so the pipe never fills.
    std::thread::spawn(|| {
        let mut sink = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut sink);
    });
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || answer(stream));
    }
}

fn answer(mut stream: std::net::TcpStream) {
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap_or_else(|e| panic!("{e}")));
    let mut head = String::new();
    let mut length = 0usize;
    let mut path = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if head.is_empty() {
            path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        }
        head.push_str(&line);
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if line.trim_end().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let payload = json!({"result":{"forwarded":true,"core":"fake","path":path}}).to_string();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}
