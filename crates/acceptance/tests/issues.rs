//! S6.1 scenarios: `issue.import` and `issue.search` answered natively with the core off. The
//! GitHub side is a stub `gh` on the sandbox `PATH` that prints fixture JSON and logs its argv;
//! nothing reaches the network.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Points the sandbox checkout's `origin` at `url` and registers it.
fn register(sb: &Sandbox, service: &Service, url: &str) -> String {
    git(&sb.repo(), &["remote", "set-url", "origin", url]);
    let reply = sb.http(
        service,
        "repo.add",
        json!({"path": sb.repo().to_string_lossy()}),
    );
    assert_eq!(reply.status, 200, "repo.add: {}", reply.body);
    reply.json()["result"]["key"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// A stub `gh`: every call appends its argv to a log, then prints `reply` (a file path, or a
/// shell snippet when `script` is given). Returns the call log path.
fn stub_gh(sb: &Sandbox, body: &str) -> PathBuf {
    let dir = sb.scratch("gh-stub");
    let log = dir.join("calls.log");
    let reply = dir.join("reply.txt");
    fs::write(&reply, body).unwrap_or_else(|e| panic!("{e}"));
    sb.stub_script(
        "gh",
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncat '{}'\n",
            log.display(),
            reply.display()
        ),
    );
    log
}

fn calls(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

fn issue_json(number: u64, title: &str, body: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "body": body,
        "labels": [{"name": "bug"}],
        "url": format!("https://github.com/acme/app/issues/{number}"),
        "state": "OPEN",
    })
}

/// 1: a registered repository with a GitHub origin returns capped plain text; control and bidi
/// characters and hidden HTML comments are removed; the argv names the repository.
#[test]
fn i1_import_returns_plain_text_from_the_github_origin() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    assert_eq!(key, "github.com/acme/app", "the key comes from origin");
    let raw = issue_json(
        217,
        "Fix\u{7} the \u{202E}bell",
        "visible line\r\n<!-- hidden note -->\n\u{202E}reversed\u{202C}\nend",
    );
    let log = stub_gh(&sb, &raw.to_string());
    let reply = sb.http(
        &service,
        "issue.import",
        json!({"repo": key, "issue": "#217"}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let result = &reply.json()["result"];
    assert_eq!(result["github"], "acme/app", "{result}");
    assert_eq!(result["number"], 217, "{result}");
    assert_eq!(result["state"], "open", "{result}");
    let title = result["title"].as_str().unwrap_or_default();
    assert!(
        !title.contains('\u{7}') && !title.contains('\u{202E}'),
        "{title:?}"
    );
    let body = result["body"].as_str().unwrap_or_default();
    assert!(
        body.contains("visible line") && body.contains("end"),
        "{body:?}"
    );
    assert!(
        !body.contains("hidden"),
        "a hidden comment reached the body: {body:?}"
    );
    assert!(
        !body.contains('\u{202E}') && !body.contains('\u{202C}'),
        "{body:?}"
    );
    assert_eq!(result["truncated"], json!({"title": false, "body": false}));
    assert_eq!(
        calls(&log),
        ["issue view 217 --repo=github.com/acme/app --json=number,title,body,labels,url,state"]
    );
}

/// 2: a non-GitHub origin fails with `not_github` and a hint, and `gh` is never spawned.
#[test]
fn i2_a_non_github_origin_is_refused_before_gh_runs() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://gitlab.com/acme/app.git");
    let log = stub_gh(&sb, "[]");
    let error = refused(
        &sb,
        &service,
        "issue.search",
        json!({"repo": key, "query": "crash"}),
    );
    assert_eq!(error["data"]["reason"], "not_github", "{error}");
    assert!(
        error["hint"].as_str().is_some_and(|hint| !hint.is_empty()),
        "{error}"
    );
    assert!(!log.exists(), "gh was spawned: {:?}", calls(&log));
    let error = refused(
        &sb,
        &service,
        "issue.import",
        json!({"repo": key, "issue": "1"}),
    );
    assert_eq!(error["data"]["reason"], "not_github", "{error}");
    assert!(!log.exists(), "gh was spawned for import");
}

/// 3: a `gh` that hangs fails in bounded time and leaves no process behind.
#[test]
fn i3_a_hanging_gh_fails_on_its_deadline_and_leaves_no_process() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let dir = sb.scratch("hang");
    let pid_file = dir.join("gh.pid");
    sb.stub_script(
        "gh",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 300\n",
            pid_file.display()
        ),
    );
    let started = Instant::now();
    let error = refused(
        &sb,
        &service,
        "issue.import",
        json!({"repo": key, "issue": "5"}),
    );
    let elapsed = started.elapsed();
    assert_eq!(error["code"], "unavailable", "{error}");
    assert_eq!(error["data"]["reason"], "gh_failed", "{error}");
    // The shipped deadline is 20 s (the TypeScript value); see the report for the spec's "about 5 s".
    assert!(elapsed < Duration::from_secs(40), "took {elapsed:?}");
    let pid = fs::read_to_string(&pid_file).unwrap_or_default();
    let pid = pid.trim();
    assert!(!pid.is_empty(), "the stub never started");
    let gone = sb.wait_until(Duration::from_secs(5), || {
        !Command::new("/bin/kill")
            .args(["-0", pid])
            .status()
            .is_ok_and(|s| s.success())
    });
    assert!(gone, "gh process {pid} is still running");
}

/// 4: a body over 64 KiB is cut at the byte cap on a character boundary.
#[test]
fn i4_a_long_body_is_cut_on_a_character_boundary() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let long = "é".repeat(40_000); // 80,000 bytes of two-byte characters
    let _log = stub_gh(&sb, &issue_json(9, "Long", &long).to_string());
    let reply = sb.http(&service, "issue.import", json!({"repo": key, "issue": "9"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let result = &reply.json()["result"];
    let body = result["body"].as_str().unwrap_or_default();
    assert!(body.len() <= 64 * 1024, "{} bytes", body.len());
    assert!(
        body.len() > 60 * 1024,
        "cut too early: {} bytes",
        body.len()
    );
    assert!(body.chars().all(|c| c == 'é'), "a character was split");
    assert_eq!(result["truncated"]["body"], true, "{result}");
}

/// 5: a planner search keeps only this repository's issues, whatever gh returned.
#[test]
fn i5_search_keeps_only_this_repositorys_issues() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let list = json!([
        {"number": 3, "title": "Crash on start", "labels": [], "url": "https://github.com/acme/app/issues/3", "state": "OPEN"},
        {"number": 4, "title": "Elsewhere", "labels": [], "url": "https://github.com/other/app/issues/4", "state": "OPEN"},
    ]);
    let log = stub_gh(&sb, &list.to_string());
    let reply = sb.http(
        &service,
        "issue.search",
        json!({"repo": key, "query": "crash"}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let result = &reply.json()["result"];
    let issues = result["issues"].as_array().cloned().unwrap_or_default();
    assert_eq!(issues.len(), 1, "{result}");
    assert_eq!(issues[0]["number"], 3, "{result}");
    assert!(!result.to_string().contains("other/app"), "{result}");
    assert_eq!(calls(&log).len(), 1, "{:?}", calls(&log));
}

/// 6: a search that names another repository is refused before gh runs.
#[test]
fn i6_a_repo_qualifier_in_the_query_is_refused_before_gh() {
    let sb = off();
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let log = stub_gh(&sb, "[]");
    let error = refused(
        &sb,
        &service,
        "issue.search",
        json!({"repo": key, "query": "repo:other/app crash"}),
    );
    assert!(error["message"].is_string(), "{error}");
    assert!(!log.exists(), "gh was spawned: {:?}", calls(&log));
}

/// 7: executor sessions are refused, and gh is not spawned.
#[test]
fn i7_an_executor_session_is_refused_before_gh() {
    let mut sb = off();
    sb.set_env("PACER_ROLE", "executor");
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let log = stub_gh(&sb, &issue_json(1, "x", "y").to_string());
    let error = refused(
        &sb,
        &service,
        "issue.import",
        json!({"repo": key, "issue": "1"}),
    );
    assert_eq!(error["code"], "not_allowed", "{error}");
    assert!(!log.exists(), "gh was spawned for an executor");
}

/// 8: gh receives only the allowlisted environment: its own login variables pass through,
/// pacer's and unrelated secret-looking variables and GH_HOST do not.
#[test]
fn i8_gh_receives_only_the_allowlisted_environment() {
    let mut sb = off();
    sb.set_env("PACER_AUTH_TOKEN", "pacer-secret");
    sb.set_env("OPENAI_API_KEY", "unrelated-secret");
    sb.set_env("GH_HOST", "evil.example.invalid");
    sb.set_env("GH_TOKEN", "gh-login");
    let service = sb.serve();
    let key = register(&sb, &service, "https://github.com/acme/app.git");
    let dir = sb.scratch("gh-env");
    let env_file = dir.join("env.txt");
    let reply = dir.join("reply.json");
    fs::write(&reply, issue_json(2, "Env", "body").to_string()).unwrap_or_else(|e| panic!("{e}"));
    sb.stub_script(
        "gh",
        &format!(
            "#!/bin/sh\nenv > '{}'\ncat '{}'\n",
            env_file.display(),
            reply.display()
        ),
    );
    let reply = sb.http(&service, "issue.import", json!({"repo": key, "issue": "2"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let seen = fs::read_to_string(&env_file).unwrap_or_default();
    let names: Vec<&str> = seen
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect();
    assert!(
        seen.contains("GH_TOKEN=gh-login"),
        "GH_TOKEN should pass through: {names:?}"
    );
    assert!(seen.contains("GH_PROMPT_DISABLED=1"), "{names:?}");
    for forbidden in [
        "PACER_AUTH_TOKEN",
        "OPENAI_API_KEY",
        "GH_HOST",
        "PACER_HOME",
    ] {
        assert!(
            !names.contains(&forbidden),
            "{forbidden} reached gh: {names:?}"
        );
    }
    assert!(
        !seen.contains("pacer-secret") && !seen.contains("unrelated-secret"),
        "{names:?}"
    );
    assert!(!seen.contains("evil.example.invalid"), "{names:?}");
}
