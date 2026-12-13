//! Installed planner hooks: no client connection, core resolution or repair on this path.
mod guard;
mod history;
mod messaging;
mod session;
mod status;
mod text;
mod tokens;
use crate::{
    env::CliEnv,
    roles::{self, Gate},
    router,
    table::VERBS,
};
use pacer_foundation::Ctx;
use std::{
    io::{IsTerminal, Read},
    time::Duration,
};

pub(crate) fn dispatch(args: &[String]) -> Option<i32> {
    let status_hook =
        args.first().map(String::as_str) == Some("status") && args.iter().any(|a| a == "--hook");
    let msg_hook = args.get(..2).is_some_and(|a| a == ["msg", "hook"]);
    if !status_hook
        && !msg_hook
        && !matches!(
            args.first().map(String::as_str),
            Some("statusline" | "session-start" | "guard" | "_activity" | "_task-history")
        )
    {
        return None;
    }
    if msg_hook
        && (args.len() != 5
            || !matches!(args[2].as_str(), "session" | "stop" | "prompt")
            || args[3] != "--planner"
            || !matches!(args[4].as_str(), "claude-code" | "codex"))
    {
        eprintln!("usage: pacer msg hook session|stop|prompt --planner <claude-code|codex>");
        return Some(2);
    }
    if status_hook && let Some(error) = status_usage(&args[1..]) {
        eprintln!("{error}");
        return Some(2);
    }
    let env = CliEnv::from_process();
    let (verb, rest) = router::find(VERBS, args)?;
    if roles::gate(&env, verb, &rest) != Gate::Allow {
        return Some(0);
    }
    if args[0] == "_task-history" {
        if args.len() != 1 {
            eprintln!("usage: pacer _task-history");
            return Some(2);
        }
        if env
            .vars
            .get("PACER_HISTORY_PARENT_PIPE")
            .is_some_and(|v| v == "1")
        {
            std::thread::spawn(|| {
                let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
                std::process::exit(0);
            });
        }
        return Some(match history::maintain(&Ctx::from_env().at_now()) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("pacer: task history maintenance failed: {error}");
                1
            }
        });
    }
    if args[0] == "_activity" {
        #[cfg(feature = "test-seams")]
        if let Ok(path) = std::env::var("PACER_TEST_ACTIVITY_STARTED") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{}", std::process::id());
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
            .and_then(|rt| {
                rt.block_on(pacer_status::activity::rebuild_activity(
                    &Ctx::from_env().at_now(),
                ))
                .map_err(|e| e.to_string())
            });
        return Some(match result {
            Ok(_) => 0,
            Err(error) => {
                eprintln!("pacer: {error}");
                1
            }
        });
    }
    // The TS stdin window is separate from the guard's ten-second decision window.
    let ctx = Ctx::from_env().at_now();
    let input = stdin();
    let guard = args[0] == "guard";
    let cursor = planner(args) == "cursor";
    let statusline = args[0] == "statusline";
    // Only statusline has the cutover's bounded silent-cache contract.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::panic::set_hook(Box::new(|_| {}));
    let args = args.to_vec();
    let _ = std::thread::Builder::new()
        .name("pacer-hook".into())
        .spawn(move || {
            let output = match args[0].as_str() {
                "statusline" => status::statusline(&ctx, &input),
                "msg" => messaging::run(&ctx, &args, &input).unwrap_or_default(),
                "guard" => guard::run(&ctx, &planner(&args), &input),
                "status" => session::status_hook(
                    &ctx,
                    args.windows(2)
                        .find(|a| a[0] == "--hook")
                        .map_or("", |a| a[1].as_str()),
                    &input,
                ),
                "session-start" => session::start(&ctx, &planner(&args), &input),
                _ => String::new(),
            };
            let _ = tx.send(output);
        });
    let result = if guard {
        rx.recv_timeout(Duration::from_secs(10))
    } else if statusline {
        rx.recv_timeout(Duration::from_millis(1500))
    } else {
        rx.recv()
            .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
    };
    match result {
        Ok(output) if !output.is_empty() => println!("{output}"),
        Ok(_) => {}
        Err(error) => {
            if guard && cursor {
                println!("{{\"permission\":\"allow\"}}");
            }
            let _ = crate::hooks::fault(verb, &env, &error.to_string());
        }
    }
    Some(0)
}

fn status_usage(args: &[String]) -> Option<String> {
    let usage = "usage: pacer status [--line | --json | --hook <planner>]";
    let mut modes = Vec::new();
    let mut bad = Vec::new();
    let mut selected = "";
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--line" | "--json" => modes.push(args[i].as_str()),
            "--hook" => {
                modes.push("--hook");
                if let Some(v) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                    selected = v;
                    i += 1;
                }
            }
            "--no-color" => {}
            "--width" => {
                let value = args.get(i + 1).filter(|v| !v.starts_with("--"));
                if !value.is_some_and(|v| {
                    !v.is_empty()
                        && v.bytes().all(|c| c.is_ascii_digit())
                        && v.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0)
                }) {
                    bad.push("--width needs a positive integer".to_owned());
                }
                if value.is_some() {
                    i += 1;
                }
            }
            arg => bad.push(arg.to_owned()),
        }
        i += 1;
    }
    if modes.contains(&"--line") {
        return None;
    }
    if !bad.is_empty() {
        return Some(format!(
            "pacer status: unknown argument {}\n{usage}",
            bad.iter()
                .map(|v| format!("\"{v}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if modes.len() > 1 {
        return Some(format!(
            "pacer status: give only one of --line, --json, --hook <planner>\n{usage}"
        ));
    }
    if !["claude-code", "codex", "cursor", "opencode"].contains(&selected) {
        return Some(
            "pacer status: --hook needs a planner: claude-code, codex, cursor, opencode".into(),
        );
    }
    None
}

fn stdin() -> String {
    if std::io::stdin().is_terminal() {
        return String::new();
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut bytes);
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        let _ = tx.send(String::from_utf8_lossy(bytes).into_owned());
    });
    rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
}

fn planner(args: &[String]) -> String {
    args.windows(2)
        .find(|p| p[0] == "--planner")
        .map(|p| p[1].clone())
        .unwrap_or_default()
}

// JSON.parse accepts lone UTF-16 surrogates and overflow numbers. The shared parser's
// preview preserves the scalar fields that choose a hook's action instead of rejecting
// an otherwise valid event because an unrelated field contains a non-scalar string.
fn input(text: &str) -> Option<serde_json::Value> {
    pacer_js_json::WireReply::parse(text)
        .ok()
        .map(|v| v.preview().clone())
}

#[cfg(test)]
mod tests;

// Quote code units through the shared JSON codec; a split surrogate stays exact.
fn quoted_units(units: &[u16]) -> String {
    serde_json::to_vec(&pacer_js_json::Utf16String::from_units(units.to_vec()))
        .ok()
        .and_then(|json| pacer_js_json::quoted::parse(&json).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}
