#![allow(clippy::unwrap_used)]
use super::*;
use crate::provider_proc::testkit::stub;
use nix::{sys::signal::kill, unistd::Pid};
use pacer_foundation::Ctx;
use std::{fs, path::Path};

const NOW: f64 = 1_800_000_000.0;

fn ctx(dir: &Path) -> Ctx {
    Ctx {
        home: dir.join("home"),
        pacer_home: dir.join("pacer"),
        env: HashMap::from([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", dir.join("bin").display()),
            ),
            ("HOME".to_string(), dir.join("home").display().to_string()),
            ("PACER_TOKEN".to_string(), "must-not-leak".to_string()),
        ]),
        now: NOW,
    }
}

fn bin(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    bin
}

fn request<'a>(ctx: &'a Ctx, params: &'a Value, home: Option<&'a str>) -> ReadRequest<'a> {
    ReadRequest {
        params,
        now: NOW,
        ctx,
        account_home: home,
    }
}

fn pid_gone(pid: &str) -> bool {
    kill(Pid::from_raw(pid.trim().parse().unwrap()), None).is_err()
}

const LIVE_ANSWER: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"rateLimits":{"primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1900000000},"secondary":{"usedPercent":10.5,"windowDurationMins":10080,"resetsAt":1900600000}}}}"#;

fn codex_stub(dir: &Path, answer: &str) {
    let log = dir.join("codex.log");
    stub(
        &bin(dir),
        "codex",
        &format!(
            r#"echo "$@" > {log}.argv
echo "$CODEX_HOME|$PACER_TOKEN|$HOME" > {log}.env
while IFS= read -r line; do
  echo "$line" >> {log}.in
  case "$line" in *'"id":2'*) echo '{{"method":"note"}}'; echo '{answer}';; esac
done"#,
            log = log.display(),
            answer = answer
        ),
    );
}

#[test]
fn codex_live_reads_both_windows_from_the_app_server() {
    let dir = tempfile::tempdir().unwrap();
    codex_stub(dir.path(), LIVE_ANSWER);
    let c = ctx(dir.path());
    let params = json!({"provider": "codex", "usage": "quota", "refresh": true, "readOnly": false});
    let reading = read_codex_live(&request(&c, &params, Some("/tmp/codex-home"))).unwrap();
    assert_eq!(reading["source"], "provider-cli");
    assert_eq!(reading["stale"], false);
    assert_eq!(reading["capturedAt"], 1_800_000_000);
    assert_eq!(reading["windows"][0]["name"], "5h");
    assert_eq!(reading["windows"][0]["usedPct"], 42);
    assert_eq!(reading["windows"][0]["resetsAt"], 1_900_000_000);
    assert_eq!(reading["windows"][0]["lengthS"], 18_000);
    assert_eq!(reading["windows"][0]["paced"], false);
    assert_eq!(reading["windows"][1]["name"], "weekly");
    assert_eq!(reading["windows"][1]["usedPct"].as_f64(), Some(10.5));
    assert_eq!(reading["windows"][1]["paced"], true);
    let log = dir.path().join("codex.log");
    let argv = std::fs::read_to_string(format!("{}.argv", log.display())).unwrap();
    assert_eq!(argv.trim(), "-s read-only -a never app-server");
    // The environment is the minimal one: CODEX_HOME in, the service token out.
    let env = std::fs::read_to_string(format!("{}.env", log.display())).unwrap();
    assert!(env.starts_with("/tmp/codex-home||"), "{env}");
    // The three-line exchange is exactly what the TypeScript host wrote.
    let sent = std::fs::read_to_string(format!("{}.in", log.display())).unwrap();
    assert_eq!(sent.lines().count(), 3);
    assert!(sent.contains("account/rateLimits/read"));
}

#[test]
fn a_codex_stub_that_never_answers_is_a_stale_timed_out_reading_with_no_child_left() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    stub(
        &bin(dir.path()),
        "codex",
        &format!("sleep 30 &\necho $$ $! > {}\nwait", pids.display()),
    );
    let c = ctx(dir.path());
    let params = json!({"refresh": true});
    // On a loaded host the stub may not have written its pids before a short timeout fires;
    // grow the timeout until it has.
    let mut wait = 300;
    let reading = loop {
        let reading = read_codex_live_within(
            &request(&c, &params, Some("/tmp/h")),
            Duration::from_millis(wait),
        )
        .unwrap();
        if pids.exists() || wait > 10_000 {
            break reading;
        }
        wait *= 3;
    };
    assert_eq!(reading["stale"], true);
    assert_eq!(reading["error"], "Codex usage request timed out");
    assert_eq!(reading["windows"], json!([]));
    for pid in std::fs::read_to_string(&pids).unwrap().split_whitespace() {
        assert!(pid_gone(pid), "pid {pid} survived the timeout");
    }
}

#[test]
fn codex_live_failures_are_stale_readings_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let params = json!({"refresh": true});
    // No codex binary on PATH.
    bin(dir.path());
    let r = read_codex_live(&request(&c, &params, Some("/tmp/h"))).unwrap();
    assert_eq!(
        (r["stale"].clone(), r["error"].clone()),
        (json!(true), json!("Codex usage request failed"))
    );
    // Non-zero exit.
    stub(&bin(dir.path()), "codex", "exit 2");
    let r = read_codex_live(&request(&c, &params, Some("/tmp/h"))).unwrap();
    assert_eq!(r["error"], "Codex usage request failed");
    // An error answer, and an answer with no usable window.
    codex_stub(dir.path(), r#"{"id":2,"error":{"message":"no"}}"#);
    let r = read_codex_live(&request(&c, &params, Some("/tmp/h"))).unwrap();
    assert_eq!(r["error"], "Codex usage unavailable");
    codex_stub(
        dir.path(),
        r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":150,"windowDurationMins":300}}}}"#,
    );
    let r = read_codex_live(&request(&c, &params, Some("/tmp/h"))).unwrap();
    assert_eq!(r["error"], "Codex returned no quota windows");
}

#[test]
fn codex_live_stops_a_stub_that_floods_stdout() {
    let dir = tempfile::tempdir().unwrap();
    stub(
        &bin(dir.path()),
        "codex",
        "yes aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let c = ctx(dir.path());
    let params = json!({"refresh": true});
    let error = read_codex_live(&request(&c, &params, Some("/tmp/h"))).unwrap_err();
    assert!(error.0.contains("exceeds per-stream limit"));
}

#[test]
fn a_read_only_codex_refresh_reads_the_logs_and_spawns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("spawned");
    stub(
        &bin(dir.path()),
        "codex",
        &format!("touch {}", marker.display()),
    );
    let c = ctx(dir.path());
    let params = json!({"provider": "codex", "usage": "quota", "refresh": true, "readOnly": true,
        "resources": {"codexSessions": dir.path().join("sessions")}});
    let reading = crate::readers::CodexReader
        .read(&request(&c, &params, Some("/tmp/h")))
        .unwrap();
    assert_eq!(reading["error"], "no Codex session logs");
    assert!(!marker.exists());
}

fn ark_stub(dir: &Path, stdout: &str, code: i32) {
    let count = dir.join("ark.count");
    stub(
        &bin(dir),
        "arkcli",
        &format!(
            "echo \"$@\" >> {count}\ncat <<'JSON'\n{stdout}\nJSON\nexit {code}",
            count = count.display()
        ),
    );
}

fn spawns(dir: &Path, name: &str) -> usize {
    std::fs::read_to_string(dir.join(name)).map_or(0, |t| t.lines().count())
}

const PLAN: &str = r#"{"items":[{"product":"coding-plan","subscribed":true,"periods":[
 {"label":"session","percent":12.5,"reset_at":"2027-01-15T10:00:00Z"},
 {"label":"weekly","percent":40,"reset_at":1800600000},
 {"label":"monthly","percent":7,"reset_at":"2027-03-31T00:00:00Z"},
 {"label":"yearly","percent":1,"reset_at":1}]}]}"#;

#[test]
fn arkcli_plan_gives_the_session_weekly_and_monthly_windows() {
    let dir = tempfile::tempdir().unwrap();
    ark_stub(dir.path(), PLAN, 0);
    let c = ctx(dir.path());
    let params =
        json!({"provider": "arkcli", "usage": "quota", "refresh": false, "readOnly": false});
    let reading = read_arkcli(&request(&c, &params, None)).unwrap();
    assert_eq!(reading["source"], "provider-cli");
    assert_eq!(reading["availability"]["state"], "ready");
    assert_eq!(reading["availability"]["reason"], "subscription_active");
    assert_eq!(reading["availability"]["validUntil"], 1_800_000_600);
    let w = &reading["windows"];
    assert_eq!(w.as_array().unwrap().len(), 3);
    assert_eq!(w[0]["name"], "5h");
    assert_eq!(w[0]["usedPct"].as_f64(), Some(12.5));
    assert_eq!(w[0]["resetsAt"], 1_800_007_200);
    assert_eq!(w[0]["lengthS"], 18_000);
    assert_eq!(w[1]["name"], "weekly");
    assert_eq!(w[1]["lengthS"], 604_800);
    assert_eq!(w[1]["paced"], true);
    // 2027-03-31 minus one month clamps to 2027-02-28: 31 days.
    assert_eq!(w[2]["name"], "monthly");
    assert_eq!(w[2]["lengthS"], 31 * 86_400);
    // The argument vector is fixed.
    let argv = std::fs::read_to_string(dir.path().join("ark.count")).unwrap();
    assert_eq!(argv.trim(), "usage plan --product coding-plan");
    // The answer is cached for ten minutes: a second read does not spawn.
    let again = read_arkcli(&request(&c, &params, None)).unwrap();
    assert_eq!(again["windows"], reading["windows"]);
    assert_eq!(spawns(dir.path(), "ark.count"), 1);
    // A refresh spawns again.
    let refresh = json!({"refresh": true});
    read_arkcli(&request(&c, &refresh, None)).unwrap();
    assert_eq!(spawns(dir.path(), "ark.count"), 2);
    assert!(c.pacer_home.join("cache/arkcli-usage-plan.json").exists());
}

#[test]
fn an_expired_ark_login_is_unknown_authentication_failed() {
    let dir = tempfile::tempdir().unwrap();
    ark_stub(
        dir.path(),
        r#"{"items":[{"product":"coding-plan","error":"sso sts: refresh_token expired"}]}"#,
        0,
    );
    let c = ctx(dir.path());
    let params = json!({});
    let reading = read_arkcli(&request(&c, &params, None)).unwrap();
    assert_eq!(reading["availability"]["state"], "unknown");
    assert_eq!(reading["availability"]["reason"], "authentication_failed");
    assert_eq!(
        reading["error"],
        "Ark CLI sign-in required. Run arkcli auth login."
    );
    assert_eq!(reading["windows"], json!([]));
}

#[test]
fn ark_unsubscribed_failed_and_malformed_answers_have_their_own_states() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let params = json!({"refresh": true});
    let read = |stdout: &str| {
        ark_stub(dir.path(), stdout, 0);
        read_arkcli(&request(&c, &params, None)).unwrap()
    };
    let r = read(r#"{"items":[{"product":"coding-plan","subscribed":false}]}"#);
    assert_eq!(
        (&r["availability"]["state"], &r["availability"]["reason"]),
        (&json!("unavailable"), &json!("subscription_missing"))
    );
    assert_eq!(r["error"], "no active coding-plan subscription");
    let r = read(r#"{"items":[]}"#);
    assert_eq!(r["availability"]["reason"], "subscription_missing");
    let r = read(r#"{"items":[{"product":"coding-plan","error":"boom"}]}"#);
    assert_eq!(r["availability"]["reason"], "subscription_failed");
    assert_eq!(r["error"], "Could not read coding-plan subscription.");
    let r = read(r#"{"items":[{"product":"other"}]}"#);
    assert_eq!(
        (&r["availability"]["state"], &r["availability"]["reason"]),
        (&json!("unknown"), &json!("subscription_response_invalid"))
    );
    let r = read(r#"{"nope":1}"#);
    assert_eq!(r["error"], "invalid coding-plan subscription response");
}

#[test]
fn ark_failure_without_a_cache_is_an_error_reading_and_with_a_cache_a_stale_one() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    // Missing binary, no cache.
    bin(dir.path());
    let params = json!({"refresh": true});
    let r = read_arkcli(&request(&c, &params, None)).unwrap();
    assert_eq!(r["windows"], json!([]));
    assert_eq!(r["stale"], false);
    assert!(r["error"].as_str().unwrap().contains("not found"));
    // A good read, then the CLI fails an hour later: the old plan comes back stale.
    ark_stub(dir.path(), PLAN, 0);
    read_arkcli(&request(&c, &params, None)).unwrap();
    stub(&bin(dir.path()), "arkcli", "echo down >&2; exit 4");
    let later = ReadRequest {
        now: NOW + 3600.0,
        ..request(&c, &params, None)
    };
    let r = read_arkcli(&later).unwrap();
    assert_eq!(r["stale"], true);
    assert_eq!(r["availability"]["state"], "unknown");
    assert_eq!(r["capturedAt"], 1_800_000_000);
    assert_eq!(r["error"], "arkcli exited 4: down");
    assert_eq!(r["windows"].as_array().unwrap().len(), 3);
    // Beyond six hours the stale plan is dropped.
    let much_later = ReadRequest {
        now: NOW + 7.0 * 3600.0,
        ..request(&c, &params, None)
    };
    let r = read_arkcli(&much_later).unwrap();
    assert_eq!(r["windows"], json!([]));
    assert_eq!(r["capturedAt"], Value::Null);
}

#[test]
fn a_slow_ark_cli_is_stopped_at_its_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    stub(&bin(dir.path()), "arkcli", "exec sleep 30");
    let params = json!({});
    let started = std::time::Instant::now();
    let error = run_json(&request(&c, &params, None), ARK_ARGV, 200, "arkcli").unwrap_err();
    assert_eq!(error, "arkcli exited 1: ");
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_command_stopped_at_its_timeout_fails_even_if_it_exits_zero_with_output() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    stub(
        &bin(dir.path()),
        "arkcli",
        "trap '' TERM\necho '{\"items\":[]}'\nsleep 30\nexit 0",
    );
    let params = json!({});
    let error = run_json(&request(&c, &params, None), ARK_ARGV, 500, "arkcli").unwrap_err();
    assert!(error.starts_with("arkcli exited 1"), "{error}");
}

#[test]
fn read_only_mode_spawns_nothing_and_keeps_a_stale_cache_stale() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    ark_stub(dir.path(), PLAN, 0);
    let warm = json!({"refresh": true});
    read_arkcli(&request(&c, &warm, None)).unwrap();
    assert_eq!(spawns(dir.path(), "ark.count"), 1);
    // Twenty minutes on, past the ten-minute ttl: read-only must not spawn.
    let read_only = json!({"readOnly": true, "refresh": true});
    let later = ReadRequest {
        now: NOW + 1200.0,
        ..request(&c, &read_only, None)
    };
    let r = read_arkcli(&later).unwrap();
    assert_eq!(spawns(dir.path(), "ark.count"), 1);
    assert_eq!(r["stale"], true);
    assert_eq!(r["error"], "not refreshed in read-only mode");
    assert_eq!(r["windows"].as_array().unwrap().len(), 3);
    // The cache file was not rewritten.
    let file: Value = read_json(&c.pacer_home.join("cache/arkcli-usage-plan.json")).unwrap();
    assert_eq!(file["capturedAt"], 1_800_000_000);
    // With no cache at all, read-only is an error reading and still spawns nothing.
    let empty_dir = tempfile::tempdir().unwrap();
    let c2 = ctx(empty_dir.path());
    ark_stub(empty_dir.path(), PLAN, 0);
    let r = read_arkcli(&request(&c2, &read_only, None)).unwrap();
    assert_eq!(r["windows"], json!([]));
    assert_eq!(spawns(empty_dir.path(), "ark.count"), 0);
    assert!(!c2.pacer_home.join("cache").exists());
}

fn stats_stub(dir: &Path, stdout: &str) {
    stub(
        &bin(dir),
        "opencode",
        &format!(
            "echo \"$@\" >> {}\ncat <<'JSON'\n{stdout}\nJSON",
            dir.join("oc.count").display()
        ),
    );
}

const STATS: &str = r#"{"models":[
 {"model":{"providerID":"acme","id":"big"},"tokens":{"input":1000,"output":500,"reasoning":500},"cost":2.5},
 {"model":{"providerID":"acme","id":"big"},"tokens":{"input":2000},"cost":0.5},
 {"model":{"providerID":"acme","id":"small"},"tokens":{"input":9},"cost":99}]}"#;

#[test]
fn metered_cost_gives_spend_and_a_dollar_window() {
    let dir = tempfile::tempdir().unwrap();
    stats_stub(dir.path(), STATS);
    let c = ctx(dir.path());
    let params = json!({"provider": "metered", "usage": "metered", "model": "acme/big",
        "weeklyUsd": 10, "weeklyTokens": null, "refresh": false, "readOnly": false});
    let r = read_metered(&request(&c, &params, None)).unwrap();
    assert_eq!(r["source"], "metered");
    assert_eq!(r["spendUsd"], 3);
    assert_eq!(r["windows"][0]["name"], "7d $");
    assert_eq!(r["windows"][0]["usedPct"], 30);
    assert_eq!(r["windows"][0]["lengthS"], 604_800);
    assert_eq!(r["windows"][0]["resetsAt"], Value::Null);
    assert_eq!(r["windows"][0]["paced"], false);
    assert_eq!(r["stale"], false);
    let argv = std::fs::read_to_string(dir.path().join("oc.count")).unwrap();
    assert_eq!(
        argv.trim(),
        "stats --standalone --models --cost --json --days 7"
    );
    // Cached for five minutes.
    read_metered(&request(&c, &params, None)).unwrap();
    assert_eq!(spawns(dir.path(), "oc.count"), 1);
    // A token budget alone uses the tokens window (4000 of 8000).
    let tokens = json!({"model": "acme/big", "weeklyUsd": null, "weeklyTokens": 8000});
    let r = read_metered(&request(&c, &tokens, None)).unwrap();
    assert_eq!(r["windows"][0]["name"], "7d");
    assert_eq!(r["windows"][0]["usedPct"], 50);
    assert_eq!(r["spendUsd"], 3);
}

#[test]
fn metered_with_unknown_cost_needs_a_token_budget() {
    let dir = tempfile::tempdir().unwrap();
    stats_stub(
        dir.path(),
        r#"{"models":[{"model":{"providerID":"acme","id":"big"},"tokens":{"input":1000,"output":1000}}]}"#,
    );
    let c = ctx(dir.path());
    let tokens =
        json!({"model": "acme/big", "weeklyUsd": null, "weeklyTokens": 4000, "refresh": true});
    let r = read_metered(&request(&c, &tokens, None)).unwrap();
    assert_eq!(r["windows"][0]["name"], "7d");
    assert_eq!(r["windows"][0]["usedPct"], 50);
    assert!(r.get("spendUsd").is_none());
    for budget in [
        json!({"weeklyUsd": 5}),
        json!({"weeklyUsd": 5, "weeklyTokens": 4000}),
        json!({}),
    ] {
        let mut params = json!({"model": "acme/big", "refresh": true});
        params
            .as_object_mut()
            .unwrap()
            .extend(budget.as_object().unwrap().clone());
        let r = read_metered(&request(&c, &params, None)).unwrap();
        assert_eq!(
            r["error"], "Metered usage response is incomplete",
            "{params}"
        );
        assert_eq!(r["stale"], true);
        assert_eq!(r["windows"], json!([]));
    }
}

#[test]
fn metered_edge_cases_follow_the_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let none = json!({"model": null});
    assert_eq!(
        read_metered(&request(&c, &none, None)).unwrap()["error"],
        "metered usage needs a model"
    );
    // A model with no activity: zero spend, zero percent.
    stats_stub(dir.path(), r#"{"models":[]}"#);
    let params = json!({"model": "acme/idle", "weeklyUsd": 4, "refresh": true});
    let r = read_metered(&request(&c, &params, None)).unwrap();
    assert_eq!(
        (r["spendUsd"].clone(), r["windows"][0]["usedPct"].clone()),
        (json!(0), json!(0))
    );
    // A bad token count on the matching model is an incomplete answer.
    stats_stub(
        dir.path(),
        r#"{"models":[{"model":{"providerID":"a","id":"b"},"tokens":{"input":-1},"cost":1}]}"#,
    );
    let params = json!({"model": "a/b", "weeklyUsd": 4, "refresh": true});
    assert_eq!(
        read_metered(&request(&c, &params, None)).unwrap()["error"],
        "Metered usage response is incomplete"
    );
    // A model entry that is not an object spoils the answer even when it does not match.
    stats_stub(dir.path(), r#"{"models":[1]}"#);
    assert_eq!(
        read_metered(&request(&c, &params, None)).unwrap()["stale"],
        true
    );
    // A failing CLI is an error reading.
    stub(&bin(dir.path()), "opencode", "echo bad >&2; exit 9");
    let fresh = tempfile::tempdir().unwrap();
    let c2 = ctx(fresh.path());
    stub(&bin(fresh.path()), "opencode", "echo bad >&2; exit 9");
    let r = read_metered(&request(&c2, &params, None)).unwrap();
    assert_eq!(r["error"], "opencode stats exited 9: bad");
    assert_eq!(r["stale"], false);
}

#[test]
fn read_only_with_no_cache_is_an_error_reading_and_spawns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    stats_stub(dir.path(), STATS);
    let c = ctx(dir.path());
    let params = json!({"model": "acme/big", "weeklyUsd": 10, "readOnly": true});
    let r = read_metered(&request(&c, &params, None)).unwrap();
    assert_eq!(r["error"], "not refreshed in read-only mode");
    assert_eq!(r["windows"], json!([]));
    assert_eq!(spawns(dir.path(), "oc.count"), 0);
}

#[test]
fn a_cache_that_cannot_be_written_is_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    stats_stub(dir.path(), STATS);
    let c = ctx(dir.path());
    // `cache` is a file, so the cache directory cannot be made.
    fs::create_dir_all(&c.pacer_home).unwrap();
    fs::write(c.pacer_home.join("cache"), "x").unwrap();
    let params = json!({"model": "acme/big", "weeklyUsd": 10, "refresh": true});
    let r = read_metered(&request(&c, &params, None)).unwrap();
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .starts_with("cannot save the usage cache"),
        "{r}"
    );
    assert_eq!(r["windows"], json!([]));
}

#[test]
fn a_month_before_clamps_to_the_end_of_the_shorter_month() {
    let at = |text: &str| parse_ts(Some(&json!(text))).unwrap();
    assert_eq!(
        month_before(at("2027-03-31T12:00:00Z")),
        at("2027-02-28T12:00:00Z")
    );
    assert_eq!(
        month_before(at("2027-01-15T00:00:00Z")),
        at("2026-12-15T00:00:00Z")
    );
    assert_eq!(
        month_before(at("2028-03-30T00:00:00Z")),
        at("2028-02-29T00:00:00Z")
    );
}

#[test]
fn the_door_routes_each_provider_to_its_reader() {
    let readers = crate::readers::builtin_readers();
    let route = |provider: &str, usage: &str| {
        readers
            .iter()
            .find(|r| r.supports(provider, usage))
            .map(|r| r.id().to_string())
    };
    assert_eq!(route("claude-code", "quota").as_deref(), Some("claude"));
    assert_eq!(route("codex", "quota").as_deref(), Some("codex"));
    assert_eq!(route("arkcli", "quota").as_deref(), Some("arkcli"));
    assert_eq!(route("metered", "metered").as_deref(), Some("metered"));
    assert_eq!(route("grok", "reactive").as_deref(), Some("reactive"));
    assert_eq!(route("grok", "quota"), None);
}
