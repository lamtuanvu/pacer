//! Terminal notifier registration and presentation, ported from
//! `src/dashboard/notifier.ts`. The lease is renewed well inside its 45 s
//! lapse; presentation is a bell plus iTerm2 OSC 9 when the terminal allows it.

use pacer_tui::controller::{DashClient, DashError};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Write,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// Renew well inside the 45 s lease lapse.
pub const HEARTBEAT_MS: u64 = 30_000;
/// iTerm2 OSC 9 payload length, after control characters are removed.
pub const NOTIFY_OSC_MAX: usize = 200;
pub const NOTIFY_LINE_MAX: usize = 160;

fn client_id_of(result: &Value) -> Option<String> {
    result
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// A registered TUI notifier. Dropping it stops the heartbeat; the service
/// lease still lapses on its own (exit never unregisters, as in the TS port).
pub struct RegisteredNotifier {
    pub client_id: String,
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl RegisteredNotifier {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.wake;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
        }
        cvar.notify_all();
    }
}

impl Drop for RegisteredNotifier {
    fn drop(&mut self) {
        self.stop();
        // The heartbeat thread is detached: it wakes on `stop` and exits on
        // its own, so a quit never waits on an in-flight service call. The
        // service lease lapses by itself (exit never unregisters, as in TS).
    }
}

/// Register this dashboard as a terminal delivery client and renew the lease
/// until the returned guard is dropped.
pub fn register_tui_notifier<C>(
    client: Arc<C>,
    version: &str,
) -> Result<RegisteredNotifier, DashError>
where
    C: DashClient + 'static,
{
    let result = client.call(
        "client.register",
        serde_json::json!({ "kind": "tui", "version": version, "notifier": true }),
    )?;
    let client_id = client_id_of(&result)
        .ok_or_else(|| DashError::new("internal", "client.register did not return a client_id"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let beat_stop = Arc::clone(&stop);
    let beat_wake = Arc::clone(&wake);
    let beat_client = Arc::clone(&client);
    let beat_id = client_id.clone();
    let handle = thread::spawn(move || {
        let (lock, cvar) = &*beat_wake;
        loop {
            let Ok(stopped) = lock.lock() else {
                break;
            };
            if *stopped {
                break;
            }
            let _ = cvar
                .wait_timeout(stopped, Duration::from_millis(HEARTBEAT_MS))
                .unwrap_or_else(|e| e.into_inner());
            if beat_stop.load(Ordering::SeqCst) {
                break;
            }
            // A missed heartbeat lapses the lease; the dashboard keeps running.
            let _ = beat_client.call(
                "client.heartbeat",
                serde_json::json!({ "client_id": beat_id }),
            );
        }
    });
    let _ = handle; // detached; the stop flag and condvar end the loop
    Ok(RegisteredNotifier {
        client_id,
        stop,
        wake,
    })
}

/// Present when `recipients` lists this client, or when a legacy event names
/// it and has no recipient list.
pub fn should_present_notify(data: &Value, client_id: &str) -> bool {
    if client_id.is_empty() || !data.is_object() {
        return false;
    }
    let Some(recipients) = data.get("recipients") else {
        return data.get("client_id").and_then(Value::as_str) == Some(client_id);
    };
    let Some(list) = recipients.as_array() else {
        return false;
    };
    list.iter().any(|id| id.as_str() == Some(client_id))
}

/// `TERM_PROGRAM` (any value) or a known `TERM` prefix implies OSC 9 is safe.
pub fn terminal_supports_osc9(env: &HashMap<String, String>) -> bool {
    if env.get("TERM_PROGRAM").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let term = env.get("TERM").map_or("", String::as_str);
    if term.is_empty() || term == "dumb" {
        return false;
    }
    let lower = term.to_ascii_lowercase();
    [
        "xterm",
        "screen",
        "tmux",
        "alacritty",
        "kitty",
        "wezterm",
        "ghostty",
        "vscode",
        "rxvt",
        "ansi",
        "cygwin",
        "konsole",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn visible(value: Option<&Value>) -> String {
    let Some(text) = value.and_then(Value::as_str) else {
        return String::new();
    };
    text.chars()
        .filter(|&c| c as u32 > 0x1f && c != '\u{7f}')
        .collect()
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn osc_body(data: &Value) -> String {
    if !data.is_object() {
        return "pacer".to_string();
    }
    let body = visible(data.get("body"));
    let title = visible(data.get("title"));
    clip(
        if !body.is_empty() {
            &body
        } else if !title.is_empty() {
            &title
        } else {
            "pacer"
        },
        NOTIFY_OSC_MAX,
    )
}

/// Bell, plus a clipped OSC 9 toast when the terminal looks capable.
pub fn present_terminal_notify<W: Write>(
    stdout: &mut W,
    data: &Value,
    env: &HashMap<String, String>,
) {
    let mut chunk = "\x07".to_string();
    if terminal_supports_osc9(env) {
        chunk.push_str(&format!("\x1b]9;{}\x07", osc_body(data)));
    }
    // A closed terminal must not take the dashboard down.
    let _ = stdout.write_all(chunk.as_bytes());
    let _ = stdout.flush();
}

/// One visible status-line flash with control characters removed.
pub fn terminal_notify_line(data: &Value) -> String {
    if !data.is_object() {
        return String::new();
    }
    let title = visible(data.get("title"));
    let body = visible(data.get("body"));
    let line = if !title.is_empty() && !body.is_empty() && body != title {
        format!("{title}: {body}")
    } else if !title.is_empty() {
        title
    } else {
        body
    };
    clip(&line, NOTIFY_LINE_MAX)
}

/// Present a `notify` event addressed to this client; returns the flash line
/// for the controller's footer when one is available.
pub fn notify_event<W: Write>(
    stdout: &mut W,
    event: &Value,
    client_id: Option<&str>,
    env: &HashMap<String, String>,
) -> Option<String> {
    if event.get("type").and_then(Value::as_str) != Some("notify") {
        return None;
    }
    let id = client_id?;
    let data = event.get("data")?;
    if !should_present_notify(data, id) {
        return None;
    }
    present_terminal_notify(stdout, data, env);
    let line = terminal_notify_line(data);
    if line.is_empty() { None } else { Some(line) }
}
