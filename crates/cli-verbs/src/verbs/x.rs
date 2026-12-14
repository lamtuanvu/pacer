//! Run a plugin command, forwarding literal argv and bounded UTF-8 stdin.
use crate::{
    caller_policy,
    error::CliError,
    invocation::Invocation,
    table::{Arg, Kind},
};
use pacer_foundation::api::Code;
use serde_json::json;
use std::io::{self, IsTerminal, Read};
mod text;
pub use text::plugin_text;
pub const ARGS: &[Arg] = &[Arg {
    name: "args",
    kind: Kind::Str,
    required: false,
    variadic: true,
    help: "plugin, command and literal arguments",
}];
const INPUT_MAX: usize = 256 * 1024;
fn id(s: &str) -> bool {
    s.len() >= 2
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn shown(s: &str) -> String {
    json!(plugin_text(s).chars().take(40).collect::<String>()).to_string()
}
fn stdin() -> Result<Option<String>, CliError> {
    use nix::sys::stat::{SFlag, fstat};
    if io::stdin().is_terminal() {
        return Ok(None);
    }
    let stat = fstat(io::stdin()).map_err(|e| CliError::invalid(e.to_string()))?;
    let ty = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
    if ![SFlag::S_IFIFO, SFlag::S_IFREG, SFlag::S_IFSOCK].contains(&ty) {
        return Ok(None);
    }
    let (done, waiting) = std::sync::mpsc::channel();
    let note = std::thread::spawn(move || {
        if matches!(
            waiting.recv_timeout(std::time::Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            eprintln!("pacer: waiting for standard input to end; for none, add </dev/null");
        }
    });
    let mut bytes = Vec::new();
    let read = io::stdin()
        .lock()
        .take((INPUT_MAX + 1) as u64)
        .read_to_end(&mut bytes);
    let _ = done.send(());
    let _ = note.join();
    read.map_err(|e| CliError::invalid(e.to_string()))?;
    if bytes.len() > INPUT_MAX {
        return Err(CliError::invalid("standard input is over 256 KiB"));
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| CliError::invalid("standard input is not UTF-8 text"))
}
fn invoke(
    inv: &mut Invocation<'_>,
    plugin: &str,
    command: &str,
    argv: &[String],
) -> Result<i32, CliError> {
    let mut p = json!({"plugin":plugin,"command":command,"argv":argv});
    let cwd = std::env::current_dir().ok();
    caller_policy::check(
        inv.env,
        "plugin.command.run",
        p.as_object()
            .ok_or_else(|| CliError::invalid("invalid plugin arguments"))?,
        cwd.as_deref(),
    )?;
    if let Some(input) = stdin()? {
        p["stdin"] = json!(input);
    }
    let r = inv.call("plugin.command.run", p)?;
    let stdout = plugin_text(r["stdout"].as_str().unwrap_or(""));
    let stderr = plugin_text(r["stderr"].as_str().unwrap_or(""));
    if !stdout.is_empty() {
        inv.io.line(&stdout);
    }
    if !stderr.is_empty() {
        inv.io.error_line(&stderr);
    }
    Ok(r["exitCode"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(1))
}
pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let pos = inv.args.positionals.clone();
    let Some(plugin) = pos.first() else {
        inv.io
            .error_line("usage: pacer x <plugin> <command> [args...]");
        return Ok(2);
    };
    if !id(plugin) {
        inv.io.error_line(&format!("pacer x: {} is not a plugin name (lowercase letters, digits and hyphens); see pacer plugin list",shown(plugin)));
        return Ok(2);
    }
    let Some(command) = pos.get(1) else {
        inv.io.error_line(&format!(
            "pacer x: name a command of {plugin}: pacer x {plugin} <command> [args...]"
        ));
        return Ok(2);
    };
    if !id(command) {
        inv.io.error_line(&format!(
            "pacer x: {} is not a command name (lowercase letters, digits and hyphens)",
            shown(command)
        ));
        return Ok(2);
    }
    invoke(inv, plugin, command, &pos[2..]).map_err(|e| {
        let mut out = CliError::new(Code::Unavailable, plugin_text(&e.message));
        out.hint = e.hint.map(|h| plugin_text(&h));
        out.exit = Some(1);
        out
    })
}
