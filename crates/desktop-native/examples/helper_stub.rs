//! A fake desktop update helper for the pipe tests. It speaks the helper's side of the pipe
//! (`ota/helper.rs`): it reads the bootstrap and one command, records what it observed in
//! `$PACER_HOME/stub-observed.json`, then plays the script named in `$PACER_HOME/stub-mode`.
//! It is never installed or signed; tests copy it into a temporary app bundle.
use pacer_desktop_native::frame;
use serde_json::{Value, json};
use std::path::PathBuf;

fn main() {
    std::process::exit(run().unwrap_or(3));
}

fn reply(binding: &Value, sequence: u64, extra: Value) -> Value {
    let mut value = binding.clone();
    for key in ["command", "candidate", "target", "channel"] {
        value.as_object_mut().map(|o| o.remove(key));
    }
    value["sequence"] = json!(sequence);
    if let (Some(object), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        object.extend(extra.clone());
    }
    value
}

fn run() -> Option<i32> {
    let home = PathBuf::from(std::env::var_os("PACER_HOME")?);
    let mode = std::fs::read_to_string(home.join("stub-mode")).ok()?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let bootstrap = frame::read_value(&mut input).ok()??;
    if mode.trim() == "hang" {
        // Ignores its stdin closing: only a kill ends it early.
        std::thread::sleep(std::time::Duration::from_secs(60));
        return Some(4);
    }
    let command = frame::read_value(&mut input).ok()??;
    let env: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    let observed = json!({
        "ppid": nix::unistd::getppid().as_raw(),
        "bootstrap": bootstrap,
        "argv": std::env::args().skip(1).collect::<Vec<_>>(),
        "env": env,
        "command": command["command"],
    });
    std::fs::write(home.join("stub-observed.json"), observed.to_string()).ok()?;
    let hello = json!({"kind":"hello","version":"1.0.0","bundleId":"dev.pacer.desktop","arch":command["target"]["arch"]});
    frame::write_value(&mut output, &reply(&command, 0, hello)).ok()?;
    let mode = mode.trim();
    if mode == "close-before-prepared" {
        return Some(1);
    }
    let tx = command["transactionId"].clone();
    let prepared = json!({"kind":"prepared","reservationId":tx,"journalSha256":"b".repeat(64)});
    frame::write_value(&mut output, &reply(&command, 1, prepared)).ok()?;
    let authorization = frame::read_value(&mut input).ok()??;
    if authorization["kind"] != "authorize-install" {
        return Some(2);
    }
    let authorized = json!({"kind":"authorized","reservationId":tx,"journalSha256":"b".repeat(64)});
    frame::write_value(&mut output, &reply(&command, 2, authorized)).ok()?;
    let outcome = if mode == "restore" {
        "restored"
    } else {
        "committed"
    };
    frame::write_value(
        &mut output,
        &reply(&command, 3, json!({"kind":"outcome","outcome":outcome})),
    )
    .ok()?;
    Some(0)
}
