//! S4.6 scenarios: the release feed and `update.check`, answered natively with the core off.
#![allow(clippy::unwrap_used)]
//! Feeds are `file://` directories or a loopback fixture server on an ephemeral port; nothing
//! reaches the real release host. `launchctl` and `systemctl` on PATH are recording stubs.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

fn off() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    // The sandbox default opts out; these scenarios use fixture feeds only.
    sb.set_env("PACER_NO_UPDATE_CHECK", "0");
    // The service manager is never reached by these scenarios; if something tries, the stub
    // records it and fails, instead of the real tool running.
    let stubs = sb.home().parent().unwrap().join("stubs");
    for tool in ["launchctl", "systemctl"] {
        let path = stubs.join(tool);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\necho {tool} \"$@\" >> '{}/service-tool-calls'\nexit 1\n",
                stubs.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    sb
}

fn no_service_tool_calls(sb: &Sandbox) {
    let log = sb.home().parent().unwrap().join("stubs/service-tool-calls");
    assert!(
        !log.exists(),
        "a service tool was called: {:?}",
        fs::read_to_string(log)
    );
}

fn feed_dir(sb: &Sandbox, name: &str, files: &[(&str, &str)]) -> String {
    let dir = sb.home().parent().unwrap().join(name);
    fs::create_dir_all(&dir).unwrap();
    for (file, body) in files {
        fs::write(dir.join(file), body).unwrap();
    }
    format!("file://{}", dir.display())
}

/// A loopback fixture feed: path -> (status, extra header, body). Counts requests.
struct Feed {
    base: String,
    hits: Arc<AtomicUsize>,
}

fn serve_feed(routes: HashMap<&'static str, (u16, Option<String>, String)>) -> Feed {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let routes = Arc::new(Mutex::new(routes));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let (status, header, body) = routes
                .lock()
                .unwrap()
                .get(path.as_str())
                .cloned()
                .unwrap_or((404, None, String::new()));
            let extra = header.map(|h| format!("{h}\r\n")).unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Feed { base, hits }
}

fn check(sb: &Sandbox, args: Value) -> Value {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("update.check", args);
    assert!(reply.get("error").is_none(), "{reply}");
    let _ = rpc.finish();
    reply["result"].clone()
}

fn cache(sb: &Sandbox) -> Value {
    let text = fs::read_to_string(sb.pacer_home().join("update-check.json"))
        .unwrap_or_else(|e| panic!("no update-check.json: {e}"));
    serde_json::from_str(&text).unwrap()
}

#[test]
fn s4_6_1_a_newer_stable_is_available_and_cached_for_24_hours() {
    let mut sb = off();
    let feed = Feed {
        ..serve_feed(HashMap::from([(
            "/latest.json",
            (200, None, r#"{"version":"99.0.0"}"#.to_owned()),
        )]))
    };
    sb.set_env("PACER_RELEASE_BASE", &feed.base);
    let first = check(&sb, json!({}));
    assert_eq!(first["available"], true, "{first}");
    assert_eq!(first["latest"], "99.0.0");
    assert_eq!(cache(&sb)["latest"], "99.0.0");
    assert_eq!(cache(&sb)["channel"], "stable");
    let hits = feed.hits.load(Ordering::SeqCst);
    assert_eq!(hits, 1);
    let second = check(&sb, json!({}));
    assert_eq!(second["latest"], "99.0.0");
    assert_eq!(
        feed.hits.load(Ordering::SeqCst),
        hits,
        "a cached check must not fetch"
    );
    check(&sb, json!({"force": true}));
    assert_eq!(feed.hits.load(Ordering::SeqCst), hits + 1);
    no_service_tool_calls(&sb);
}

#[test]
fn s4_6_1b_a_file_feed_works_the_same() {
    let mut sb = off();
    let base = feed_dir(&sb, "feed", &[("latest.json", r#"{"version":"v99.1.0"}"#)]);
    sb.set_env("PACER_RELEASE_BASE", &base);
    let result = check(&sb, json!({}));
    assert_eq!(result["available"], true, "{result}");
    assert_eq!(result["latest"], "99.1.0");
    assert!(sb.pacer_home().join("update-check.json").exists());
}

#[test]
fn s4_6_2_nightly_answers_when_stable_fails_and_the_warning_names_the_stable_feed() {
    let mut sb = off();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "update_channel: nightly\n",
    )
    .unwrap_or_else(|_| {
        fs::create_dir_all(sb.pacer_home()).unwrap();
        fs::write(
            sb.pacer_home().join("strategy.yaml"),
            "update_channel: nightly\n",
        )
        .unwrap();
    });
    let base = feed_dir(
        &sb,
        "feed",
        &[(
            "cli-nightly.json",
            r#"{"version":"99.0.0-nightly.202612100000"}"#,
        )],
    );
    sb.set_env("PACER_RELEASE_BASE", &base);
    let result = check(&sb, json!({}));
    assert_eq!(result["latest"], "99.0.0-nightly.202612100000", "{result}");
    assert_eq!(result["available"], true);
    let error = result["error"].as_str().unwrap_or_default();
    assert!(error.starts_with("stable feed failed: "), "{result}");
    assert!(error.contains("latest.json"), "{result}");
    assert_eq!(cache(&sb)["channel"], "nightly");
}

#[test]
fn s4_6_3_flow_style_strategy_with_update_check_false_disables_the_check() {
    let mut sb = off();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "{planner: claude-code, update_check: false}\n",
    )
    .unwrap();
    let base = feed_dir(&sb, "feed", &[("latest.json", r#"{"version":"99.0.0"}"#)]);
    sb.set_env("PACER_RELEASE_BASE", &base);
    let result = check(&sb, json!({"force": true}));
    assert_eq!(result["disabled"], true, "{result}");
    assert_eq!(result["available"], false);
    assert!(!sb.pacer_home().join("update-check.json").exists());
}

#[test]
fn s4_6_3b_the_environment_opts_out_too() {
    let mut sb = off();
    sb.set_env("PACER_NO_UPDATE_CHECK", "1");
    let result = check(&sb, json!({}));
    assert_eq!(result["disabled"], true, "{result}");
}

#[test]
fn s4_6_4_a_redirect_to_http_or_with_userinfo_fails_closed() {
    for location in [
        "http://127.0.0.1:1/latest.json",
        "https://user:pw@example.invalid/latest.json",
    ] {
        let mut sb = off();
        let feed = serve_feed(HashMap::from([(
            "/latest.json",
            (302, Some(format!("Location: {location}")), String::new()),
        )]));
        sb.set_env("PACER_RELEASE_BASE", &feed.base);
        let result = check(&sb, json!({}));
        assert_eq!(result["available"], false, "{result}");
        assert_eq!(result["latest"], Value::Null, "{result}");
        let error = result["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("redirect must target https:// without user info"),
            "{result}"
        );
        // Only the one request reached the fixture: the redirect was not followed.
        assert_eq!(feed.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn s4_6_5_a_homebrew_or_npm_or_bundled_executable_reports_managed_by() {
    type Case = (
        &'static str,
        &'static str,
        Option<(&'static str, &'static str)>,
    );
    let cases: [Case; 3] = [
        ("brew", "Cellar/pacer/9.9.9/bin/pacer", None),
        ("desktop", "pacer.app/Contents/Resources/pacer", None),
        ("npm", "plain/pacer", Some(("PACER_INSTALL_METHOD", "npm"))),
    ];
    for (by, rel, env) in cases {
        let mut sb = off();
        let exe = sb.home().parent().unwrap().join("exe").join(rel);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "#!/bin/sh\n").unwrap();
        sb.set_env("PACER_BIN", &exe.to_string_lossy());
        if let Some((k, v)) = env {
            sb.set_env(k, v);
        }
        sb.set_env("PACER_NO_UPDATE_CHECK", "1");
        let result = check(&sb, json!({}));
        let expected = if by == "brew" { "homebrew" } else { by };
        assert_eq!(result["managedBy"], expected, "{result}");
        assert!(
            result["managedHint"]
                .as_str()
                .is_some_and(|h| !h.is_empty()),
            "{result}"
        );
        no_service_tool_calls(&sb);
    }
}

#[test]
fn s4_6_5b_an_unmanaged_executable_reports_nothing() {
    let mut sb = off();
    let exe = sb.home().parent().unwrap().join("exe/plain/pacer");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "#!/bin/sh\n").unwrap();
    sb.set_env("PACER_BIN", &exe.to_string_lossy());
    sb.set_env("PACER_NO_UPDATE_CHECK", "1");
    let result = check(&sb, json!({}));
    assert!(result.get("managedBy").is_none(), "{result}");
}

#[test]
fn s4_6_7_a_broken_strategy_keeps_the_opt_out() {
    let mut sb = off();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "update_check: false\nfoo: [unclosed\n",
    )
    .unwrap();
    let base = feed_dir(&sb, "feed", &[("latest.json", r#"{"version":"99.0.0"}"#)]);
    sb.set_env("PACER_RELEASE_BASE", &base);
    let result = check(&sb, json!({"force": true}));
    assert_eq!(result["disabled"], true, "{result}");
    assert!(!sb.pacer_home().join("update-check.json").exists());
}

#[test]
fn s4_6_8_an_invalid_active_name_reads_strategy_yaml() {
    let mut sb = off();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("active"), "Bad Name\n").unwrap();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "update_check: false\n",
    )
    .unwrap();
    let base = feed_dir(&sb, "feed", &[("latest.json", r#"{"version":"99.0.0"}"#)]);
    sb.set_env("PACER_RELEASE_BASE", &base);
    let result = check(&sb, json!({"force": true}));
    assert_eq!(result["disabled"], true, "{result}");
}

#[test]
fn s4_6_9_managed_by_is_reported_beside_a_live_check() {
    let mut sb = off();
    let base = feed_dir(&sb, "feed", &[("latest.json", r#"{"version":"99.0.0"}"#)]);
    sb.set_env("PACER_RELEASE_BASE", &base);
    let exe = sb
        .home()
        .parent()
        .unwrap()
        .join("exe/Cellar/pacer/1.0.0/bin/pacer");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "#!/bin/sh\n").unwrap();
    sb.set_env("PACER_BIN", &exe.to_string_lossy());
    let result = check(&sb, json!({}));
    assert_eq!(result["available"], true, "{result}");
    assert_eq!(result["managedBy"], "homebrew", "{result}");
}
