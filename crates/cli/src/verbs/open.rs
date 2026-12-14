//! `pacer open`: desktop deep links and single-use browser sign-in URLs.
use crate::env::CliEnv;
use pacer_foundation::Ctx;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const USAGE: &str = "usage: pacer open [--print] [--logout] [--browser] [<screen>]  open the pacer app (requires pacer serve)";

fn screen_route(screen: &str) -> String {
    let mut parts = screen.trim_start_matches('/').split('/');
    let name = parts.next().unwrap_or("");
    let rest: Vec<_> = parts.collect();
    if name == "executors" && rest == ["add"] {
        return "/settings/add-executor".into();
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
    format!(
        "/{}",
        std::iter::once(root)
            .chain(rest.iter().copied())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("/")
    )
}

fn invoke(env: &HashMap<String, String>, args: &[&str], seconds: u64) -> Option<(bool, String)> {
    let mut child = Command::new(args[0])
        .args(&args[1..])
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain concurrently, bounding memory even when an opener is noisy.
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut kept = Vec::new();
        let mut stream = stdout;
        let mut buf = [0; 4096];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            let n = n.min(65536_usize.saturating_sub(kept.len()));
            kept.extend_from_slice(&buf[..n]);
        }
        let _ = tx.send(String::from_utf8_lossy(&kept).into_owned());
    });
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Some((
                    status.success(),
                    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_default(),
                ));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn apply(args: &[String], env: &CliEnv) -> Result<String, (i32, String)> {
    let screens: Vec<_> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if screens.len() > 1
        || args.iter().any(|a| {
            a.starts_with("--") && !matches!(a.as_str(), "--print" | "--logout" | "--browser")
        })
    {
        return Err((2, USAGE.into()));
    }
    let ctx = Ctx::with(
        env.home.clone(),
        env.pacer_home.clone(),
        env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    )
    .at_now();
    if args.iter().any(|a| a == "--logout") {
        pacer_server::serve::sessions::clear(&ctx).map_err(|e| (1, format!("pacer: {e}")))?;
        return Ok("Signed out of the pacer app.".into());
    }
    let port = match &env.port {
        crate::env::Port::Default => 4317,
        crate::env::Port::Explicit(port) => *port,
        crate::env::Port::Invalid(_) => {
            return Err((
                1,
                "pacer isn't running. Start it with: pacer service install".into(),
            ));
        }
    };
    let base = format!("http://127.0.0.1:{port}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .into();
    let healthy = agent
        .get(format!("{base}/health"))
        .call()
        .is_ok_and(|mut r| {
            r.status().is_success()
                && r.headers().get("x-pacer").is_some_and(|v| v == "1")
                && r.body_mut()
                    .with_config()
                    .limit(65536)
                    .read_to_string()
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .is_some_and(|v| v["ok"] == true)
        });
    if !healthy {
        return Err((
            1,
            "pacer isn't running. Start it with: pacer service install".into(),
        ));
    }
    let route = screen_route(screens.first().map_or("overview", |s| s.as_str()));
    let print = args.iter().any(|a| a == "--print");
    let browser = args.iter().any(|a| a == "--browser");
    let deep_link = format!(
        "pacer://{}",
        if route == "/" {
            "overview"
        } else {
            &route[1..]
        }
    );
    let desktop_args = if cfg!(target_os = "macos") {
        vec!["open", "-b", "dev.pacer.desktop", &deep_link]
    } else {
        vec!["xdg-open", &deep_link]
    };
    if !print && !browser && invoke(&env.vars, &desktop_args, 5).is_some_and(|r| r.0) {
        return Ok("Opened the pacer desktop app.".into());
    }
    let code =
        pacer_server::serve::app_codes::create(&ctx).map_err(|e| (1, format!("pacer: {e}")))?;
    let mut url =
        url::Url::parse(&format!("{base}/app/auth")).map_err(|e| (1, format!("pacer: {e}")))?;
    url.query_pairs_mut().append_pair("code", &code);
    url.set_fragment(Some(&route));
    if print {
        return Ok(url.to_string());
    }
    if !browser
        && invoke(&env.vars, &["orca", "status"], 5).is_some_and(|r| {
            r.0 && r.1.match_indices("runtimeReachable:").any(|(index, _)| {
                r.1[index + "runtimeReachable:".len()..]
                    .trim_start()
                    .starts_with("true")
            })
        })
        && invoke(
            &env.vars,
            &[
                "orca",
                "tab",
                "create",
                "--url",
                url.as_str(),
                "--worktree",
                "active",
            ],
            10,
        )
        .is_some_and(|r| r.0)
    {
        return Ok("Opened the pacer app in an Orca browser tab.".into());
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if invoke(&env.vars, &[opener, url.as_str()], 10).is_some_and(|r| r.0) {
        Ok(String::new())
    } else {
        Err((
            1,
            "pacer: could not open the browser; run pacer open --print".into(),
        ))
    }
}

pub fn run(args: &[String], vars: &HashMap<String, String>) -> i32 {
    match apply(args, &CliEnv::from_vars(vars.clone())) {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            0
        }
        Err((code, err)) => {
            eprintln!("{err}");
            code
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn screen_aliases_keep_the_ts_routes() {
        for (input, expected) in [
            ("overview", "/"),
            ("tasks/one", "/sessions/one"),
            ("executors/add", "/settings/add-executor"),
            ("/accounts", "/settings/accounts"),
            ("custom/path", "/custom/path"),
        ] {
            assert_eq!(super::screen_route(input), expected);
        }
    }
}
