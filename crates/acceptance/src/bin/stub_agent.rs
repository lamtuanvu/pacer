//! `pacer-stub-agent`: plays back the JSON recipe named by `PACER_STUB_SCRIPT`.
use serde_json::Value;
use std::io::{BufRead, Write};

fn main() {
    let path = std::env::var("PACER_STUB_SCRIPT")
        .unwrap_or_else(|_| panic!("PACER_STUB_SCRIPT is not set"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {path}: {error}"));
    let steps: Vec<Value> = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{path} is not a recipe: {error}"));
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for step in steps {
        if let Some(value) = step.get("emit") {
            let _ = writeln!(stdout, "{value}");
            let _ = stdout.flush();
        } else if let Some(ms) = step.get("sleep_ms").and_then(Value::as_u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        } else if step.get("wait_line").is_some() {
            let mut line = String::new();
            let _ = stdin.lock().read_line(&mut line);
        } else if let Some(file) = step.get("write_file") {
            let target = file["path"].as_str().unwrap_or("out.txt");
            let _ = std::fs::write(target, file["text"].as_str().unwrap_or(""));
        } else if let Some(code) = step.get("exit").and_then(Value::as_i64) {
            std::process::exit(i32::try_from(code).unwrap_or(1));
        }
    }
}
