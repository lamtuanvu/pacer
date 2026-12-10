//! S5.2 scenarios: repositories, repository messaging policy and file search, answered
//! natively with the core off.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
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
        .env("GIT_AUTHOR_NAME", "Acceptance")
        .env("GIT_AUTHOR_EMAIL", "acceptance@example.invalid")
        .env("GIT_COMMITTER_NAME", "Acceptance")
        .env("GIT_COMMITTER_EMAIL", "acceptance@example.invalid")
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn second_checkout(sb: &Sandbox, name: &str) -> std::path::PathBuf {
    let dir = sb.home().join(name);
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    git(&dir, &["init", "-b", "main"]);
    fs::write(dir.join("file.txt"), "x\n").unwrap_or_else(|e| panic!("{e}"));
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-m", "init"]);
    git(&dir, &["branch", "topic"]);
    dir
}

fn repos_file(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("state").join("repos.json")).unwrap_or_default()
}

/// 1: a registered checkout deleted from disk is pruned after the throttle; the other keeps its branches.
#[test]
fn r1_a_deleted_checkout_is_pruned_and_the_other_shows_branches() {
    let sb = off();
    let service = sb.serve();
    let kept = sb.repo();
    let gone = second_checkout(&sb, "gone");
    ok(
        &sb,
        &service,
        "repo.add",
        json!({"path": kept.to_string_lossy()}),
    );
    ok(
        &sb,
        &service,
        "repo.add",
        json!({"path": gone.to_string_lossy()}),
    );
    let gone_text = gone
        .canonicalize()
        .unwrap_or(gone.clone())
        .to_string_lossy()
        .into_owned();
    fs::remove_dir_all(&gone).unwrap_or_else(|e| panic!("{e}"));
    // The first read shows both (nothing is probed yet) and starts the background probe.
    let list = ok(&sb, &service, "repo.list", json!({}));
    assert_eq!(list.as_array().map(Vec::len), Some(2), "{list}");
    // The probe re-checks a path once a minute; the entry is hidden as soon as it sees the
    // deletion and the file is rewritten once the one-minute prune throttle has passed.
    assert!(
        sb.wait_until(Duration::from_secs(90), || {
            ok(&sb, &service, "repo.list", json!({}))
                .as_array()
                .map(Vec::len)
                == Some(1)
        }),
        "the deleted checkout is still listed"
    );
    assert!(
        sb.wait_until(Duration::from_secs(90), || {
            ok(&sb, &service, "repo.list", json!({}));
            !repos_file(&sb).contains(&gone_text)
        }),
        "the deleted checkout was never pruned: {}",
        repos_file(&sb)
    );
    let list = ok(&sb, &service, "repo.list", json!({}));
    assert_eq!(list[0]["branches"], json!(["main"]), "{list}");
}

/// 2: an absolute path derives the repository key; the file is 0600 and written under its lock.
#[test]
fn r2_messaging_policy_set_with_an_absolute_path_derives_the_key() {
    let sb = off();
    let service = sb.serve();
    let repo = sb.repo();
    let path = repo.to_string_lossy().into_owned();
    let added = ok(&sb, &service, "repo.add", json!({"path": path}));
    let key = added["key"].as_str().unwrap_or_default().to_owned();
    assert!(!key.is_empty(), "{added}");
    let mut events = sb.events(&service, None);
    let set = ok(
        &sb,
        &service,
        "project.messaging.set",
        json!({"repo": path, "expect_rev": 0, "rules": [], "max_turns": 7}),
    );
    // One `config` event for the write, not two.
    let mut configs = 0;
    while let Some(data) = events.next_data(Duration::from_secs(3)) {
        if data.contains(r#""area":"project-messaging""#) {
            configs += 1;
        }
    }
    assert_eq!(configs, 1, "config events for one write");
    assert_eq!(set["repo"], json!(key), "{set}");
    assert_eq!(set["rev"], 1, "{set}");
    let file = sb.pacer_home().join("project-messaging.json");
    let mode = fs::metadata(&file)
        .unwrap_or_else(|e| panic!("{e}"))
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    assert!(fs::read_to_string(&file).unwrap_or_default().contains(&key));
    let got = ok(&sb, &service, "project.messaging.get", json!({"repo": key}));
    assert_eq!(got["max_turns"], 7, "{got}");
    // A stale revision conflicts; remove keeps the revision moving.
    let error = refused(
        &sb,
        &service,
        "project.messaging.remove",
        json!({"repo": path, "expect_rev": 0}),
    );
    assert_eq!(error["code"], "conflict", "{error}");
    let removed = ok(
        &sb,
        &service,
        "project.messaging.remove",
        json!({"repo": path, "expect_rev": 1}),
    );
    assert_eq!(removed["rev"], 2, "{removed}");
}

/// 3: a corrupt policy file is `invalid_input` naming the file, never a forward, and is not overwritten.
#[test]
fn r3_a_corrupt_policy_file_is_invalid_and_left_alone() {
    let sb = off();
    let service = sb.serve();
    let file = sb.pacer_home().join("project-messaging.json");
    fs::write(&file, "{ not json").unwrap_or_else(|e| panic!("{e}"));
    let error = refused(
        &sb,
        &service,
        "project.messaging.get",
        json!({"repo": "github.com/acme/app"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("project-messaging.json"),
        "{error}"
    );
    let error = refused(
        &sb,
        &service,
        "project.messaging.set",
        json!({"repo": "github.com/acme/app", "expect_rev": 0, "rules": []}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert_eq!(fs::read_to_string(&file).unwrap_or_default(), "{ not json");
}

/// 4: `files.search` never returns anything outside the worktree.
#[test]
fn r4_file_search_stays_inside_the_worktree() {
    let sb = off();
    let service = sb.serve();
    let repo = sb.repo();
    fs::create_dir_all(repo.join("src")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(repo.join("src").join("needle.txt"), "x").unwrap_or_else(|e| panic!("{e}"));
    std::os::unix::fs::symlink("/etc", repo.join("escape")).unwrap_or_else(|e| panic!("{e}"));
    std::os::unix::fs::symlink("/etc/hosts", repo.join("needle-link"))
        .unwrap_or_else(|e| panic!("{e}"));
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "files"]);
    ok(
        &sb,
        &service,
        "repo.add",
        json!({"path": repo.to_string_lossy()}),
    );
    let found = ok(&sb, &service, "files.search", json!({"query": "needle"}));
    let paths: Vec<&str> = found["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["path"].as_str())
        .collect();
    // A tracked symlink that matches is listed by name only: nothing behind it is read.
    assert_eq!(paths, vec!["needle-link", "src/needle.txt"], "{found}");
    let link = found["results"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["path"] == "needle-link")
        .cloned()
        .unwrap_or(Value::Null);
    assert!(link.get("size").is_none(), "{link}");
    for query in ["..", "../etc", "escape/passwd", "/etc/passwd"] {
        let found = ok(&sb, &service, "files.search", json!({"query": query}));
        assert_eq!(found["results"], json!([]), "{query}: {found}");
    }
}

/// 5: two concurrent `repo.add` of one path leave one entry.
#[test]
fn r5_concurrent_repo_add_leaves_one_entry() {
    let sb = off();
    let service = sb.serve();
    let path = sb.repo().to_string_lossy().into_owned();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let reply = sb.http(&service, "repo.add", json!({"path": path}));
                assert_eq!(reply.status, 200, "{}", reply.body);
            });
        }
    });
    let list = ok(&sb, &service, "repo.list", json!({}));
    assert_eq!(list.as_array().map(Vec::len), Some(1), "{list}");
    let registry: Value = serde_json::from_str(&repos_file(&sb)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(registry.as_object().map(|m| m.len()), Some(1), "{registry}");
}
