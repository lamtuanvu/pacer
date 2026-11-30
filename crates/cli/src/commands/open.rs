//! Native `open` (`src/commands/open.ts`).
//!
//! Health-checks the served app, opens it in the desktop app, an Orca tab, or
//! the browser; `--print` prints the auth URL, `--logout` clears app sessions.

use super::{Env, ctx};
use crate::output::CmdResult;
use pacer_foundation::Ctx;
use pacer_server::serve::app_auth::{clear_sessions, create_code};
use std::time::Duration;

const USAGE: &str = "open [--print] [--logout] [--browser] [<screen>]  open the pacer app (requires pacer serve)";
const DEFAULT_PORT: u16 = 1447;
const DESKTOP_BUNDLE_ID: &str = "com.terastor.pacer";

/// `screenRoute` (`src/commands/open.ts:18-22`).
fn screen_route(screen: &str) -> String {
    let rest: Vec<&str> = screen.trim_start_matches('/').split('/').collect();
    let name = rest.first().copied().unwrap_or("");
    let tail = &rest[rest.len().min(1)..];
    if name == "executors" && tail.join("/") == "add" {
        return "/settings/add-executor".to_string();
    }
    let root = match name {
        "overview" | "home" | "setup" | "delegate" => "",
        "tasks" | "session" => "sessions",
        "executors" => "settings/executors",
        "accounts" => "settings/accounts",
        "hosts" => "settings/hosts",
        "strategy" => "settings/dispatcher",
        other => other,
    };
    let mut parts: Vec<&str> = Vec::new();
    if !root.is_empty() {
        parts.push(root);
    }
    parts.extend_from_slice(tail);
    format!("/{}", parts.join("/"))
}

pub fn open(args: &[String], env: &Env) -> CmdResult {
    let screens: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let known = ["--print", "--logout", "--browser"];
    if args
        .iter()
        .any(|a| a.starts_with("--") && !known.contains(&a.as_str()))
        || screens.len() > 1
    {
        return CmdResult::fail(2, format!("pacer: usage: pacer {USAGE}"));
    }
    let c = ctx(env);
    if args.iter().any(|a| a == "--logout") {
        clear_sessions(&c);
        return CmdResult::ok("Signed out of the pacer app.".to_string());
    }
    let port = env
        .get("PACER_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let base = format!("http://127.0.0.1:{port}");
    if !health_check(&base) {
        return CmdResult::fail(
            1,
            "pacer isn't running. Start it with: pacer service install".to_string(),
        );
    }
    let screen = screens
        .first()
        .map(|s| s.as_str())
        .unwrap_or("overview");
    let url = auth_url(&base, &c, screen);
    if args.iter().any(|a| a == "--print") {
        return CmdResult::ok(url);
    }
    if !args.iter().any(|a| a == "--browser") && open_desktop(env, screen) {
        return CmdResult::ok("Opened the pacer desktop app.".to_string());
    }
    if !args.iter().any(|a| a == "--browser") && open_in_orca(&url) {
        return CmdResult::ok("Opened the pacer app in an Orca browser tab.".to_string());
    }
    default_open(env, &url);
    CmdResult::ok(String::new())
}

fn health_check(base: &str) -> bool {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2))).build(),
    );
    let resp = agent.get(&format!("{base}/health")).call();
    match resp {
        Ok(mut body) => {
            if body.status().as_u16() != 200
                || body.headers().get("x-pacer").and_then(|v| v.to_str().ok()) != Some("1")
            {
                return false;
            }
            let bytes = body.body_mut().read_to_vec().map_err(|_| ()).ok();
            match bytes {
                Some(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                    .map(|v| v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false))
                    .unwrap_or(false),
                None => false,
            }
        }
        Err(_) => false,
    }
}

fn auth_url(base: &str, c: &Ctx, screen: &str) -> String {
    let code = create_code(c);
    let route = screen_route(screen);
    format!("{base}/app/auth?code={code}#{}", route)
}

fn open_desktop(env: &Env, screen: &str) -> bool {
    let _ = env;
    let route = screen_route(screen);
    let url = if route == "/" { "overview" } else { &route[1..] };
    let url = format!("pacer://{url}");
    run_one("open", &["-b", DESKTOP_BUNDLE_ID, &url])
}

fn open_in_orca(url: &str) -> bool {
    if !which("orca") {
        return false;
    }
    let status = std::process::Command::new("orca")
        .arg("status")
        .output()
        .ok();
    let reachable = status
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout).contains("runtimeReachable: true")
        })
        .unwrap_or(false);
    if !reachable {
        return false;
    }
    run_one("orca", &["tab", "create", "--url", url, "--worktree", "active"])
}

fn default_open(env: &Env, url: &str) -> bool {
    let _ = env;
    run_one("open", &[url])
}

fn run_one(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn which(program: &str) -> bool {
    std::process::Command::new("which")
        .arg(program)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}