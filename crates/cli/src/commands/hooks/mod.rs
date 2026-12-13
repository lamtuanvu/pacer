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
    // A stuck producer, filesystem or status reader must never hold up the planner.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::panic::set_hook(Box::new(|_| {}));
    let args = args.to_vec();
    let _ = std::thread::Builder::new()
        .name("pacer-hook".into())
        .spawn(move || {
            let ctx = Ctx::from_env().at_now();
            let input = stdin();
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
    match rx.recv_timeout(Duration::from_millis(1500)) {
        Ok(output) if !output.is_empty() => println!("{output}"),
        Ok(_) => {}
        Err(error) => {
            let _ = crate::hooks::fault(verb, &env, &error.to_string());
        }
    }
    Some(0)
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
