//! `pacer dashboard` on the Rust TUI (`src/dashboard/cli.ts`).
//!
//! One-shot mode renders a single trimmed frame to stdout. Interactive mode
//! owns the alternate screen, drives the [`pacer_tui::controller::Dashboard`]
//! from terminal keys and SSE events, and delegates attach/hand-off to child
//! `pacer` processes while the screen is suspended.

pub mod client;
pub mod notifier;
#[cfg(test)]
mod tests;

use crate::client::{Client, ConnectOpts};
use pacer_foundation::{Ctx, ctx::unix_now};
use pacer_tui::{
    controller::{DashClient, Dashboard, DashboardDeps, FallbackClient, Outcome},
    crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, poll, read},
    input::Keys,
    state::{Act, Action, Effect, Item, KeyContext, ScreenId},
    theme::detect_theme,
};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    io::{IsTerminal, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?25l";
pub const LEAVE_SCREEN: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";
pub const USAGE: &str = "usage: pacer dashboard [--plain] [--once [--screen home|review|sessions|settings] [--width N]]\n";
const NO_TTY: &str =
    "pacer dashboard needs an interactive terminal; use --once to print one frame\n";
const SCREENS: &[&str] = &["home", "review", "sessions", "settings", "setup"];
const REFRESH_EVERY_MS: u64 = 2000;
const SPINNER_EVERY_MS: u64 = 120;
const ESCAPE_FLUSH_MS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub plain: bool,
    pub once: bool,
    pub screen: String,
    pub width: Option<u64>,
}

/// Exact port of `parseArgs` (`src/dashboard/cli.ts:22-34`).
pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        plain: false,
        once: false,
        screen: "home".to_string(),
        width: None,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--plain" => options.plain = true,
            "--once" => options.once = true,
            "--screen"
                if args
                    .get(i + 1)
                    .is_some_and(|v| SCREENS.contains(&v.as_str())) =>
            {
                options.screen = args[i + 1].clone();
                i += 1;
            }
            "--width"
                if args.get(i + 1).is_some_and(|v| {
                    !v.is_empty()
                        && v.bytes().all(|b| b.is_ascii_digit())
                        && v.parse::<u64>().is_ok_and(|n| n >= 40)
                }) =>
            {
                options.width = args[i + 1].parse().ok();
                i += 1;
            }
            _ => return Err(USAGE.to_string()),
        }
        i += 1;
    }
    if (options.screen != "home" || options.width.is_some()) && !options.once {
        return Err(USAGE.to_string());
    }
    Ok(options)
}

/// Collapse the empty body of a one-shot frame (`src/dashboard/cli.ts:37-42`).
pub fn trim_frame(frame: &str) -> String {
    let lines: Vec<&str> = frame.split('\n').collect();
    if lines.len() < 3 {
        return frame.to_string();
    }
    let footer = lines.len() as i64 - 3;
    let mut end = footer;
    while end > 3 && lines[(end - 1) as usize].trim().is_empty() {
        end -= 1;
    }
    let mut out: Vec<String> = lines[..end as usize]
        .iter()
        .map(|line| line.trim_end().to_string())
        .collect();
    out.extend(
        lines[footer as usize..]
            .iter()
            .map(|line| line.trim_end().to_string()),
    );
    out.join("\n")
}

/// Turn a snapshot action (`{label, op, params, style}`) into a reducer act.
fn snapshot_act(value: &Value) -> Option<Act> {
    let label = value["label"].as_str()?.to_string();
    let op = value["op"].as_str()?.to_string();
    let params = value["params"].as_object().cloned().unwrap_or_default();
    let action = Action {
        label: label.clone(),
        op,
        params,
        style: value
            .get("style")
            .and_then(Value::as_str)
            .map(str::to_string),
        confirm: None,
    };
    Some(Act {
        label,
        effect: Effect::Action {
            action,
            fallback: None,
        },
        confirm: None,
        danger: None,
        subject: None,
    })
}

fn op_act(label: &str, op: &str, params: serde_json::Map<String, Value>) -> Act {
    Act {
        label: label.to_string(),
        effect: Effect::Action {
            action: Action {
                label: label.to_string(),
                op: op.to_string(),
                params,
                style: None,
                confirm: None,
            },
            fallback: None,
        },
        confirm: None,
        danger: None,
        subject: None,
    }
}

/// Rebuild the visible rows from the snapshot, mirroring the renderer's
/// `home.rs` items. Without these the reducer's Enter/down/row keys and the
/// attach/hand-off effects are unreachable from the native TUI.
fn visible_items(snapshot: &Value, screen: &str, supports: impl Fn(&str) -> bool) -> Vec<Item> {
    let mut items = Vec::new();
    if screen == "review" {
        if let Some(attention) = snapshot["attention"].as_array() {
            for entry in attention.iter().filter(|a| a["kind"] == "review") {
                let task_id = entry["taskId"].as_str().unwrap_or_default().to_string();
                let mut params = serde_json::Map::new();
                params.insert("id".to_string(), Value::String(task_id.clone()));
                let review_act = |verdict: &str, label: &str| {
                    let mut p = params.clone();
                    p.insert("verdict".to_string(), Value::String(verdict.to_string()));
                    Act {
                        label: label.to_string(),
                        effect: Effect::Action {
                            action: Action {
                                label: label.to_string(),
                                op: "task.review".to_string(),
                                params: p,
                                style: None,
                                confirm: None,
                            },
                            fallback: None,
                        },
                        confirm: None,
                        danger: None,
                        subject: None,
                    }
                };
                let mut item = Item {
                    id: format!("review:{task_id}"),
                    primary: Some(review_act("accept", "Mark accepted")),
                    actions: Vec::new(),
                    keys: std::collections::BTreeMap::new(),
                };
                item.keys
                    .insert("a".to_string(), review_act("accept", "Mark accepted"));
                item.keys
                    .insert("r".to_string(), review_act("reject", "Reject"));
                item.keys.insert(
                    "s".to_string(),
                    op_act("Send back", "task.review", {
                        let mut p = params.clone();
                        p.insert(
                            "verdict".to_string(),
                            Value::String("send-back".to_string()),
                        );
                        p
                    }),
                );
                items.push(item);
            }
        }
        return items;
    }
    if let Some(attention) = snapshot["attention"].as_array() {
        for entry in attention {
            let id = format!("attention:{}", entry["id"].as_str().unwrap_or_default());
            let acts: Vec<Act> = entry["actions"]
                .as_array()
                .map(|actions| {
                    actions
                        .iter()
                        .filter(|a| {
                            a["op"] == "ui.open" || supports(a["op"].as_str().unwrap_or_default())
                        })
                        .filter_map(snapshot_act)
                        .collect()
                })
                .unwrap_or_default();
            let mut item = Item {
                id,
                primary: acts.first().cloned(),
                actions: acts.into_iter().skip(1).collect(),
                keys: std::collections::BTreeMap::new(),
            };
            if supports("attention.dismiss")
                && !entry["id"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("run_review:")
            {
                let mut params = serde_json::Map::new();
                params.insert("id".to_string(), entry["id"].clone());
                item.keys.insert(
                    "x".to_string(),
                    op_act("Dismiss", "attention.dismiss", params),
                );
            }
            items.push(item);
        }
    }
    if let Some(tasks) = snapshot["tasks"].as_array() {
        for task in tasks.iter().filter(|t| {
            matches!(
                t["state"].as_str().unwrap_or_default(),
                "queued" | "running"
            )
        }) {
            let id = format!("task:{}", task["id"].as_str().unwrap_or_default());
            let mut params = serde_json::Map::new();
            params.insert("id".to_string(), task["id"].clone());
            let mut item = Item {
                id,
                primary: Some(Act {
                    label: "Open in Tasks".to_string(),
                    effect: Effect::Navigate {
                        screen: "sessions".to_string(),
                        id: Some(task["id"].as_str().unwrap_or_default().to_string()),
                        section: None,
                    },
                    confirm: None,
                    danger: None,
                    subject: None,
                }),
                actions: Vec::new(),
                keys: std::collections::BTreeMap::new(),
            };
            let live = !task["session"].is_null()
                && task["session"]["host"] != "none"
                && supports("task.attach");
            if live {
                let tid = task["id"].as_str().unwrap_or_default().to_string();
                item.keys.insert(
                    "t".to_string(),
                    Act {
                        label: "Open in a terminal window".to_string(),
                        effect: Effect::Attach {
                            id: tid.clone(),
                            target: "terminal".to_string(),
                        },
                        confirm: None,
                        danger: None,
                        subject: None,
                    },
                );
                item.keys.insert(
                    "m".to_string(),
                    Act {
                        label: "Open in a tmux pane".to_string(),
                        effect: Effect::Attach {
                            id: tid,
                            target: "tmux".to_string(),
                        },
                        confirm: None,
                        danger: None,
                        subject: None,
                    },
                );
            }
            if supports("task.stop") {
                item.keys
                    .insert("s".to_string(), op_act("Stop", "task.stop", params));
            }
            items.push(item);
        }
    }
    items
}

/// The keys the reducer needs come from the visible screen (`controller.ts:328`).
/// The library leaves `key_ctx` empty; the embedding CLI fills it from the
/// snapshot and the current frame input, so number/tab/row keys work live.
fn refresh_key_ctx<C: DashClient>(dash: &mut Dashboard<C>) {
    let input = dash.frame_input();
    let snapshot = &input["snapshot"];
    let setup_open = snapshot["setup"].is_object()
        && snapshot["setup"]["onboarded"] != true
        && snapshot["setup"]["complete"] != true;
    let mut tabs: Vec<ScreenId> = vec!["home", "review", "sessions", "runs", "settings"]
        .into_iter()
        .map(str::to_string)
        .collect();
    if setup_open {
        tabs.push("setup".to_string());
    }
    let sections = [
        "planner",
        "accounts",
        "executors",
        "machine",
        "hosts",
        "routing",
        "projects",
        "strategies",
        "updates",
        "notifications",
        "appearance",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let ops = dash.ops.clone().unwrap_or_default();
    let supports = |op: &str| ops.is_empty() || ops.iter().any(|o| o == op);
    let items = visible_items(snapshot, &dash.state.screen, supports);
    dash.key_ctx = KeyContext {
        items,
        tabs,
        sections: Some(sections),
        page: dash.deps.height.saturating_sub(2) as i64,
        wide: dash.deps.width >= 110,
        has_detail: !input["details"].is_null()
            && input["details"].as_object().is_some_and(|m| !m.is_empty()),
        repos: snapshot["repos"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["key"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        ops: dash.ops.clone().unwrap_or_default(),
        ..KeyContext::default()
    };
}

fn ctx_from(env: &HashMap<String, String>) -> Ctx {
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let pacer_home = env
        .get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    Ctx {
        home,
        pacer_home,
        env: env.clone(),
        now: unix_now(),
    }
}

fn local_ctx(ctx: &Ctx) -> Ctx {
    let mut env = ctx.env.clone();
    env.insert("PACER_API".to_string(), "inprocess".to_string());
    Ctx {
        env,
        pacer_home: ctx.pacer_home.clone(),
        home: ctx.home.clone(),
        now: ctx.now,
    }
}

type ClientT = FallbackClient<
    client::CliDashClient,
    client::CliDashClient,
    Box<dyn Fn() -> client::CliDashClient + Send + Sync>,
>;

fn build_client(ctx: &Ctx) -> Result<ClientT, String> {
    let primary = Client::connect(ctx, ConnectOpts::default()).map_err(|error| error.message)?;
    let fallback_ctx = local_ctx(ctx);
    let make_local: Box<dyn Fn() -> client::CliDashClient + Send + Sync> = Box::new(move || {
        // An in-process client only starts a local dispatcher thread; a failure
        // here means the process cannot run any native command, so failing
        // closed is correct. The switch happens at most once per dashboard.
        #[allow(clippy::expect_used)]
        let client = Client::connect(&fallback_ctx, ConnectOpts::default())
            .expect("in-process client must be available");
        client::CliDashClient::new(client)
    });
    Ok(FallbackClient::new(
        client::CliDashClient::new(primary),
        make_local,
    ))
}

fn deps(options: &Options, ctx: &Ctx, is_tty: bool, width: u16, height: u16) -> DashboardDeps {
    let update = if ctx.env.contains_key("PACER_NO_UPDATE_CHECK") {
        "disabled"
    } else {
        "unchecked"
    };
    DashboardDeps {
        theme: detect_theme(&ctx.env, is_tty, options.plain),
        version: option_env!("PACER_BUILD_VERSION")
            .unwrap_or(env!("CARGO_PKG_VERSION"))
            .to_string(),
        cwd: std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        now: ctx.now,
        width,
        height,
        time_zone: Some(
            ctx.env
                .get("TZ")
                .cloned()
                .unwrap_or_else(|| "UTC".to_string()),
        ),
        update: Some(update.to_string()),
    }
}

fn size(options: &Options, tty: bool) -> (u16, u16) {
    use pacer_tui::crossterm::terminal::size as terminal_size;
    let terminal = if tty { terminal_size().ok() } else { None };
    let width = options
        .width
        .or_else(|| terminal.map(|(w, _)| w as u64))
        .unwrap_or(100)
        .min(u16::MAX as u64) as u16;
    let height = if options.once {
        200
    } else {
        terminal
            .map(|(_, h)| h as u64)
            .unwrap_or(24)
            .min(u16::MAX as u64) as u16
    };
    (width, height)
}

/// Overwrite the previous frame in place so frames do not flicker
/// (`src/dashboard/cli.ts:53-57`).
fn paint<C: DashClient>(dash: &mut Dashboard<C>, out: &mut dyn Write) {
    let Some(frame) = dash.frames.last() else {
        return;
    };
    let text = format!("\x1b[H{}\x1b[K\x1b[J", frame.replace('\n', "\x1b[K\n"));
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

fn emit(code: i32, err: Option<&str>) -> i32 {
    if let Some(err) = err {
        let _ = std::io::stderr().write_all(err.as_bytes());
    }
    code
}

/// Entry point routed from `crates/cli/src/router.rs`.
pub fn run(args: &[String], env: &HashMap<String, String>) -> i32 {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(usage) => return emit(2, Some(&usage)),
    };
    let stdin_tty = std::io::stdin().is_terminal();
    let stdout_tty = std::io::stdout().is_terminal();
    if !options.once && (!stdin_tty || !stdout_tty) {
        return emit(2, Some(NO_TTY));
    }
    let ctx = ctx_from(env);
    let client = match build_client(&ctx) {
        Ok(client) => client,
        Err(message) => return emit(1, Some(&format!("pacer: {message}\n"))),
    };
    let (width, height) = size(&options, stdout_tty);
    // `--once` is a pipe even when invoked from a terminal (UI-4/TS parity).
    let deps = deps(&options, &ctx, !options.once && stdout_tty, width, height);
    let mut dash = Dashboard::new(client::SharedClient::new(client), deps);
    dash.state.screen = options.screen.clone();

    if options.once {
        if let Err(error) = dash.refresh() {
            return emit(1, Some(&format!("pacer: {}\n", error.message)));
        }
        dash.settle();
        let frame = format!("{}\n", trim_frame(&dash.render()));
        let _ = std::io::stdout().write_all(frame.as_bytes());
        return 0;
    }
    interactive(&ctx, &mut dash)
}

fn spawn_signals() -> mpsc::Receiver<i32> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        use tokio::signal::unix::{SignalKind, signal};
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return,
        };
        runtime.block_on(async move {
            let mut interrupt = signal(SignalKind::interrupt()).ok();
            let mut terminate = signal(SignalKind::terminate()).ok();
            let mut hangup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = async {
                    if let Some(s) = interrupt.as_mut() {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => { let _ = tx.send(130); }
                _ = async {
                    if let Some(s) = terminate.as_mut() {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => { let _ = tx.send(143); }
                _ = async {
                    if let Some(s) = hangup.as_mut() {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => { let _ = tx.send(129); }
            }
        });
    });
    rx
}

fn pacer_argv(env: &HashMap<String, String>) -> String {
    env.get("PACER_BIN")
        .filter(|path| !path.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap_or_else(|_| PathBuf::from("pacer"))
                .to_string_lossy()
                .into_owned()
        })
}

fn suspend(out: &mut dyn Write) {
    let _ = pacer_tui::crossterm::terminal::disable_raw_mode();
    let _ = out.write_all(LEAVE_SCREEN.as_bytes());
    let _ = out.flush();
}

fn resume<C: DashClient>(out: &mut dyn Write, dash: &mut Dashboard<C>) {
    let _ = pacer_tui::crossterm::terminal::enable_raw_mode();
    let _ = out.write_all(ENTER_SCREEN.as_bytes());
    let _ = out.flush();
    dash.draw();
    paint(dash, out);
}

fn child(program: &str, argv: &[String], env: &HashMap<String, String>) -> std::io::Result<i32> {
    let mut command = Command::new(program);
    command
        .args(argv)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for (name, value) in env {
        command.env(name, value);
    }
    command.status().map(|status| status.code().unwrap_or(1))
}

/// Map one crossterm key event to the byte sequence the TS `Keys` decoder sees.
fn key_text(event: KeyEvent) -> String {
    let ctrl_c = event.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(event.code, KeyCode::Char('c') | KeyCode::Char('C'));
    if ctrl_c {
        return "\x03".to_string();
    }
    match event.code {
        KeyCode::Char(ch) => ch.to_string(),
        KeyCode::Enter => "\r".to_string(),
        KeyCode::Backspace => "\x7f".to_string(),
        KeyCode::Tab => "\t".to_string(),
        KeyCode::Esc => "\x1b".to_string(),
        KeyCode::Up => "\x1b[A".to_string(),
        KeyCode::Down => "\x1b[B".to_string(),
        KeyCode::Right => "\x1b[C".to_string(),
        KeyCode::Left => "\x1b[D".to_string(),
        KeyCode::PageUp => "\x1b[5~".to_string(),
        KeyCode::PageDown => "\x1b[6~".to_string(),
        KeyCode::Home => "\x1b[H".to_string(),
        KeyCode::End => "\x1b[F".to_string(),
        _ => String::new(),
    }
}

/// Restores cooked mode and the primary screen even on panic, so a rendering
/// or transport panic never strands the operator in the alternate screen.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = pacer_tui::crossterm::terminal::disable_raw_mode();
        let mut out = std::io::stdout();
        let _ = out.write_all(LEAVE_SCREEN.as_bytes());
        let _ = out.flush();
    }
}

fn interactive(ctx: &Ctx, dash: &mut Dashboard<client::SharedClient<ClientT>>) -> i32 {
    let mut out = std::io::stdout();
    let motion = dash.theme.motion;
    let version = dash.deps.version.clone();
    if pacer_tui::crossterm::terminal::enable_raw_mode().is_err() {
        return emit(2, Some(NO_TTY));
    }
    let _guard = TerminalGuard;
    let _ = out.write_all(ENTER_SCREEN.as_bytes());
    let _ = out.flush();

    let events: Arc<Mutex<VecDeque<Value>>> = Arc::new(Mutex::new(VecDeque::new()));
    let queue = Arc::clone(&events);
    let subscription: Option<client::Subscription>;

    let signals = spawn_signals();
    let mut keys = Keys::new();
    let mut last_input = Instant::now();
    let mut next_refresh = Instant::now() + Duration::from_millis(REFRESH_EVERY_MS);
    let mut next_tick = Instant::now() + Duration::from_millis(SPINNER_EVERY_MS);
    let notifier = notifier::register_tui_notifier(Arc::new(dash.client.clone()), &version).ok();
    let mut fallback_shown = false;
    let mut exit: Option<i32> = None;

    dash.draw();
    paint(dash, &mut out);
    if let Err(error) = dash.refresh() {
        dash.report_error(&error);
    }
    refresh_key_ctx(dash);
    // Subscribe from the snapshot cursor only after the first refresh, where
    // the controller has the real `seq` (the TS dashboard does the same).
    let seq = dash
        .snapshot
        .get("seq")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    subscription = Some(client::subscribe(
        &ctx.env,
        &ctx.pacer_home,
        seq,
        move |event| {
            if let Ok(mut events) = queue.lock() {
                events.push_back(event);
            }
        },
    ));
    if dash.supports("update.check") {
        if let Err(error) = dash.client.call("update.check", serde_json::json!({})) {
            dash.report_error(&error);
        } else {
            dash.deps.update = Some("unchecked".to_string());
        }
    }
    paint(dash, &mut out);

    while exit.is_none() {
        if let Ok(signal) = signals.try_recv() {
            exit = Some(signal);
            break;
        }
        let now = Instant::now();
        let wait = next_refresh
            .saturating_duration_since(now)
            .min(next_tick.saturating_duration_since(now))
            .min(Duration::from_millis(20));
        if poll(wait).unwrap_or(false)
            && let Ok(Event::Key(event)) = read()
            && event.kind == KeyEventKind::Press
        {
            last_input = Instant::now();
            for key in keys.feed(&key_text(event)) {
                if key == "interrupt" {
                    exit = Some(130);
                    break;
                }
                match dash.key(&key) {
                    Some(Outcome::Quit) => exit = Some(0),
                    Some(Outcome::Attach { id, .. }) => {
                        suspend(&mut out);
                        // The attach command owns hand-back (it calls
                        // `task.hand_back` on its own h key), so the dashboard
                        // must not pre-empt it with its own call.
                        let argv = ["attach".to_string(), id];
                        let _ = child(&pacer_argv(&ctx.env), &argv, &ctx.env);
                        resume(&mut out, dash);
                    }
                    Some(Outcome::Handoff { argv, .. }) => {
                        suspend(&mut out);
                        let _ = child(&pacer_argv(&ctx.env), &argv, &ctx.env);
                        resume(&mut out, dash);
                    }
                    None => {}
                }
                paint(dash, &mut out);
                if exit.is_some() {
                    break;
                }
            }
        }
        if exit.is_some() {
            break;
        }
        if last_input.elapsed() >= Duration::from_millis(ESCAPE_FLUSH_MS) {
            for key in keys.flush() {
                if matches!(dash.key(&key), Some(Outcome::Quit)) {
                    exit = Some(0);
                }
                paint(dash, &mut out);
            }
            last_input = Instant::now();
        }
        if let Ok(mut pending) = events.try_lock() {
            while let Some(event) = pending.pop_front() {
                if let Some(line) = notifier::notify_event(
                    &mut out,
                    &event,
                    notifier.as_ref().map(|n| n.client_id.as_str()),
                    &ctx.env,
                ) {
                    dash.report(&line, "info");
                }
                dash.event(&event);
            }
            paint(dash, &mut out);
        }
        if Instant::now() >= next_refresh {
            if dash
                .client
                .with(|client| client.switched())
                .unwrap_or(false)
                && !fallback_shown
            {
                dash.fallback();
                fallback_shown = true;
            }
            let _ = dash.refresh();
            refresh_key_ctx(dash);
            paint(dash, &mut out);
            next_refresh = Instant::now() + Duration::from_millis(REFRESH_EVERY_MS);
        }
        if motion && Instant::now() >= next_tick {
            dash.tick();
            paint(dash, &mut out);
            next_tick = Instant::now() + Duration::from_millis(SPINNER_EVERY_MS);
        }
    }

    // Restore the terminal before joining the notifier thread; `stop` wakes
    // the heartbeat so this never waits a full 30-second lease.
    drop(_guard);
    if let Some(notifier) = notifier {
        notifier.stop();
        drop(notifier);
    }
    drop(subscription);
    exit.unwrap_or(1)
}
