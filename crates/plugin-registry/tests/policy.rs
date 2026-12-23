//! Policy plugins (S2.13): the hook the admission gate runs for an outside plugin, closed
//! mode failing closed, the redaction of what a plugin without `tasks.read` may see, and the
//! task and event brokers. Fixture plugins are `/bin/sh` drivers in a temporary home.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_foundation::Ctx;
use pacer_lifecycle::policy::{
    PolicyGate, PolicyMode, PolicyPoint, PolicyRefusal, PolicyRole, PolicySnapshot, provider,
};
use pacer_plugin_host::EventBatch;
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{CallSeal, Caller, Host, Observations, policy, seams::BoxFuture};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use support::Fx;

const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
mode=$(cat mode 2>/dev/null)
echo $$ > pid.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  case "$line" in *'"method":"$/event"'*) printf '%s\n' "$line" >> events.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      printf '%s\n' "$line" > hello.txt
      feat=$(cat features.txt 2>/dev/null || echo '["policyObservations","policyRedactionMetadata"]')
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"policy\"],\"features\":$feat}";;
    *'"method":"policy.before"'*|*'"method":"diagnostic.ping"'*|*'"method":"fx.run"'*)
      printf '%s\n' "$line" > last.txt
      [ "$mode" = die ] && exit 3
      [ "$mode" = hang ] && continue
      : > ans.txt
      if [ -f reqs.txt ]; then
        while IFS= read -r req <&3; do
          printf '%s\n' "$req"
          IFS= read -r ans
          printf '%s\n' "$ans" >> ans.txt
        done 3< reqs.txt
      fi
      reply "$id" "$(cat verdict.txt 2>/dev/null || echo '{"verdict":"allow"}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

const ID: &str = "fx-policy";
const T: Duration = Duration::from_secs(10);

struct World {
    fx: Fx,
    host: Arc<Host>,
    dir: PathBuf,
}

fn world(capabilities: &[&str], granted: &[&str], mode: &str) -> World {
    let fx = Fx::new();
    let mut m = support::manifest(ID);
    m["capabilities"] = Value::Array(
        std::iter::once("log")
            .chain(capabilities.iter().copied())
            .map(|n| json!({"name": n}))
            .collect(),
    );
    m["contributes"] = json!({"policy": {}});
    let dir = fx.install_with(ID, m);
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let strategy = fs::read_to_string(fx.ctx.pacer_home.join("strategy.yaml")).unwrap();
    fs::write(
        fx.ctx.pacer_home.join("strategy.yaml"),
        format!("{strategy}plugins:\n  policy:\n    mode: {mode}\n"),
    )
    .unwrap();
    let caps: Vec<&str> = std::iter::once("log")
        .chain(granted.iter().copied())
        .collect();
    let grant = json!({"version": "1.0.0", "capabilities": caps, "mcpTools": [], "policy": true});
    edit_config(&fx.ctx, ID, Some(false), Some(Some(grant))).unwrap();
    let raw = pacer_plugin_ops::config::read_config(&fx.ctx).unwrap();
    assert_eq!(raw["policy"]["mode"], mode, "{raw}");
    fs::set_permissions(&fx.ctx.pacer_home, fs::Permissions::from_mode(0o700)).unwrap();
    let host = fx.host();
    World { fx, host, dir }
}

impl World {
    fn verdict(&self, value: &Value) {
        fs::write(self.dir.join("verdict.txt"), value.to_string()).unwrap();
    }

    fn last(&self) -> Value {
        let text = fs::read_to_string(self.dir.join("last.txt")).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    }

    fn gate(&self, id: &str) -> PolicyGate {
        let provider = provider(&self.fx.ctx.pacer_home).expect("a provider is registered");
        let role = provider.resolve(&self.fx.ctx, id);
        let (installed, unavailable, hooks) = match role {
            PolicyRole::Hook(hook) => (vec![id.to_owned()], vec![], vec![hook]),
            PolicyRole::NotPolicy => (vec![], vec![], vec![]),
            PolicyRole::Unavailable(why) => (vec![], vec![(id.to_owned(), why)], vec![]),
        };
        let raw = pacer_plugin_ops::config::read_config(&self.fx.ctx).unwrap();
        let closed = raw["policy"]["mode"] == "closed";
        PolicyGate::new(
            PolicySnapshot {
                mode: Some(if closed {
                    PolicyMode::Closed
                } else {
                    PolicyMode::Open
                }),
                installed,
                unavailable,
            },
            hooks,
        )
    }

    /// The gate run off the async threads, as the service runs it.
    async fn decide(
        &self,
        point: PolicyPoint,
        input: Value,
        wait: Duration,
    ) -> Result<pacer_lifecycle::policy::PolicyOutcome, PolicyRefusal> {
        let gate = self.gate(ID);
        tokio::task::spawn_blocking(move || gate.apply(point, &input, Instant::now() + wait))
            .await
            .unwrap()
    }
}

fn delegate_input() -> Value {
    json!({"goal": "fix the parser", "repo": "/work/repo", "kind": null,
           "requestedExecutor": null, "placement": "auto"})
}

#[tokio::test(flavor = "multi_thread")]
async fn an_allow_leaves_the_input_and_a_veto_names_the_reason_and_the_plugin() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    let out = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap();
    assert_eq!(out.input, delegate_input());
    assert_eq!(out.policies, 1);
    w.verdict(&json!({"verdict": "veto", "reason": "no weekends"}));
    let err = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        PolicyRefusal::NotAllowed {
            reason: "no weekends".into(),
            plugin: ID.into()
        }
    );
    // The veto is on the activity feed.
    let log = fs::read_to_string(w.fx.ctx.pacer_home.join("state/activity.jsonl")).unwrap();
    assert!(
        log.contains("plugin fx-policy: delegate: no weekends"),
        "{log}"
    );
    // A review is vetoed the same way.
    let review = json!({"taskId": "t-1", "revision": 1, "state": "done", "verdict": "accept"});
    assert!(matches!(
        w.decide(PolicyPoint::Review, review, T).await,
        Err(PolicyRefusal::NotAllowed { .. })
    ));
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_without_tasks_read_never_sees_the_goal_or_the_repository() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    w.decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap();
    let wire = w.last()["params"].clone();
    let input = &wire["input"];
    assert_eq!(input["goal"], "", "{wire}");
    let repo = input["repo"].as_str().unwrap();
    assert!(
        repo.starts_with("repo:") && !repo.contains("work"),
        "{wire}"
    );
    assert_eq!(input["goalLength"], 14, "{wire}");
    assert_eq!(input["repoKey"].as_str().unwrap().len(), 64, "{wire}");
    assert_eq!(input["goalHash"].as_str().unwrap().len(), 64, "{wire}");
    assert!(!wire.to_string().contains("parser"), "{wire}");
    // The key is private, 32 bytes, in a private directory.
    let key = w.fx.ctx.pacer_home.join("state/policy-hmac.key");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::metadata(&key).unwrap().len(), 32);
    w.host.shutdown().await;

    // Declared and granted: the plugin reads the task, so it gets it.
    let w = world(&["tasks.read"], &["tasks.read"], "closed");
    let _guard = policy::register(&w.host);
    w.decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap();
    assert_eq!(w.last()["params"]["input"]["goal"], "fix the parser");
    assert_eq!(w.last()["params"]["input"]["repo"], "/work/repo");
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_in_an_open_directory_is_refused_in_both_modes() {
    for mode in ["closed", "open"] {
        let w = world(&[], &[], mode);
        let _guard = policy::register(&w.host);
        // First use creates the key in a private directory.
        w.decide(PolicyPoint::Delegate, delegate_input(), T)
            .await
            .unwrap();
        let state = w.fx.ctx.pacer_home.join("state");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
        let err = w
            .decide(PolicyPoint::Delegate, delegate_input(), T)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, PolicyRefusal::NotAllowed { reason, plugin }
                if reason.starts_with("Policy hash key cannot be accessed safely (")
                    && reason.contains("policy-hmac.key") && reason.contains("0600") && plugin == ID),
            "{mode}: {err:?}"
        );
        // A key that is not mode 0600 is refused too.
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let key = state.join("policy-hmac.key");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            w.decide(PolicyPoint::Delegate, delegate_input(), T)
                .await
                .is_err(),
            "{mode}"
        );
        w.host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn amendments_may_only_restrict_and_a_bad_one_fails_the_decision() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    // Placement moves to an isolated worktree: allowed.
    w.verdict(&json!({"verdict": "amend", "amend": {"placement": "new", "kind": "docs"}}));
    let out = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap();
    assert_eq!(out.input["placement"], "new");
    assert_eq!(out.input["kind"], "docs");
    // The executor is the host's choice; so is anything outside the three fields.
    for bad in [
        json!({"requestedExecutor": "codex"}),
        json!({"placement": "current"}),
        json!({"kind": "no-such-kind"}),
        json!({"goal": "something else"}),
    ] {
        w.verdict(&json!({"verdict": "amend", "amend": bad}));
        let err = w
            .decide(PolicyPoint::Delegate, delegate_input(), T)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, PolicyRefusal::NotAllowed { reason, plugin }
                if reason == "Policy decision failed" && plugin == ID),
            "{bad}: {err:?}"
        );
    }
    // A review cannot be amended.
    w.verdict(&json!({"verdict": "amend", "amend": {"placement": "new"}}));
    let review = json!({"taskId": "t-1", "revision": 1, "state": "done", "verdict": "accept"});
    assert!(w.decide(PolicyPoint::Review, review, T).await.is_err());
    // Route: excluding candidates is allowed, unknown ones are not.
    let route = json!({"taskId": "t-1", "candidates": ["a", "b", "c"]});
    w.verdict(&json!({"verdict": "amend", "amend": {"exclude": ["b"]}}));
    let out = w
        .decide(PolicyPoint::Route, route.clone(), T)
        .await
        .unwrap();
    assert_eq!(out.input["candidates"], json!(["a", "c"]));
    w.verdict(&json!({"verdict": "amend", "amend": {"exclude": ["zzz"]}}));
    assert!(w.decide(PolicyPoint::Route, route, T).await.is_err());
    w.host.shutdown().await;
    drop(_guard);
    // An open gate goes on, and says that an amendment was refused: a caller that cannot take one
    // reads this, not the text of a note.
    let w = world(&[], &[], "open");
    let _guard = policy::register(&w.host);
    let route = json!({"taskId": "t-1", "candidates": ["a", "b"]});
    for (point, input, bad) in [
        (
            PolicyPoint::Delegate,
            delegate_input(),
            json!({"requestedExecutor": "codex"}),
        ),
        (
            PolicyPoint::Delegate,
            delegate_input(),
            json!({"placement": "current"}),
        ),
        (
            PolicyPoint::Delegate,
            delegate_input(),
            json!({"kind": "no-such-kind"}),
        ),
        (
            PolicyPoint::Delegate,
            delegate_input(),
            json!({"goal": "something else"}),
        ),
        (
            PolicyPoint::Route,
            route.clone(),
            json!({"exclude": ["zzz"]}),
        ),
        (PolicyPoint::Route, route.clone(), json!({"candidates": []})),
    ] {
        w.verdict(&json!({"verdict": "amend", "amend": bad}));
        let out = w.decide(point, input.clone(), T).await.unwrap();
        assert!(out.amendment_refused, "{bad}");
        assert_eq!(out.input, input, "{bad}");
    }
    w.verdict(&json!({"verdict": "amend", "amend": {"exclude": ["b"]}}));
    let out = w.decide(PolicyPoint::Route, route, T).await.unwrap();
    assert!(!out.amendment_refused);
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_mode_denies_on_every_failure_and_open_mode_continues_with_a_warning() {
    // Verdicts that are not verdicts, and one that is too long.
    let bad = [
        json!("yes"),
        json!({"verdict": "maybe"}),
        json!({"verdict": "allow", "extra": 1}),
        json!({"verdict": "veto", "reason": "x".repeat(600)}),
        json!({"verdict": "allow", "amend": {}}),
        json!({}),
    ];
    for mode in ["closed", "open"] {
        let w = world(&[], &[], mode);
        let _guard = policy::register(&w.host);
        for verdict in &bad {
            w.verdict(verdict);
            let result = w.decide(PolicyPoint::Delegate, delegate_input(), T).await;
            if mode == "closed" {
                assert!(
                    matches!(&result, Err(PolicyRefusal::NotAllowed { reason, .. })
                        if reason == "Policy decision failed"),
                    "{verdict}: {result:?}"
                );
            } else {
                let out = result.unwrap_or_else(|e| panic!("{verdict}: {e:?}"));
                assert!(!out.amendment_refused, "{verdict}");
                assert_eq!(out.input, delegate_input());
                assert_eq!(out.warnings.len(), 1, "{verdict}");
                assert!(
                    out.warnings[0].contains("Policy decision failed and was ignored"),
                    "{:?}",
                    out.warnings
                );
            }
        }
        w.host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_crashed_or_missing_plugin_denies_in_closed_mode() {
    // Slow: the decision passes its deadline.
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    fs::write(w.dir.join("mode"), "hang").unwrap();
    let started = Instant::now();
    let err = w
        .decide(
            PolicyPoint::Delegate,
            delegate_input(),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PolicyRefusal::NotAllowed { reason, .. } if reason == "Policy decision failed"),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(8));
    // Crashed: it cannot be consulted, so the answer is `unavailable` (a queued task waits).
    w.host.stop(ID).await.unwrap();
    fs::write(w.dir.join("mode"), "die").unwrap();
    let err = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PolicyRefusal::Unavailable(m) if m.contains(ID)),
        "{err:?}"
    );
    w.host.shutdown().await;

    // Missing folder, refused manifest, no start gate: never an allow.
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    for (id, expect) in [("fx-gone", "plugin folder is missing")] {
        let err = {
            let gate = w.gate(id);
            tokio::task::spawn_blocking(move || {
                gate.apply(PolicyPoint::Delegate, &delegate_input(), Instant::now() + T)
            })
            .await
            .unwrap()
            .unwrap_err()
        };
        assert!(
            matches!(&err, PolicyRefusal::NotAllowed { reason, plugin }
                if reason.contains(expect) && plugin == id),
            "{err:?}"
        );
    }
    fs::write(w.dir.join("pacer-plugin.json"), "{not json").unwrap();
    let err = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PolicyRefusal::NotAllowed { reason, .. } if reason.contains("cannot be verified")),
        "{err:?}"
    );
    w.host.shutdown().await;

    // A service that owns no processes cannot run a plugin: closed mode refuses.
    let w = world(&[], &[], "closed");
    let disk = Host::disk_only(w.fx.cfg(None));
    let _guard = policy::register(&disk);
    let err = w
        .decide(PolicyPoint::Delegate, delegate_input(), T)
        .await
        .unwrap_err();
    assert!(matches!(err, PolicyRefusal::NotAllowed { .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_folder_counts_only_for_a_grant_that_may_be_a_policy() {
    for mode in ["closed", "open"] {
        let w = world(&[], &[], mode);
        let _guard = policy::register(&w.host);
        fs::remove_dir_all(&w.dir).unwrap();
        let provider = provider(&w.fx.ctx.pacer_home).unwrap();
        assert!(matches!(
            provider.resolve(&w.fx.ctx, ID),
            PolicyRole::Unavailable(_)
        ));
        let log = fs::read_to_string(w.fx.ctx.pacer_home.join("state/activity.jsonl")).unwrap();
        assert!(
            log.contains("plugin fx-policy: granted plugin cannot be verified"),
            "{mode}: {log}"
        );
    }
    // A grant recorded as "not a policy" (policy: false) with its folder gone is skipped.
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    let grant =
        json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": [], "policy": false});
    edit_config(&w.fx.ctx, ID, Some(false), Some(Some(grant))).unwrap();
    fs::remove_dir_all(&w.dir).unwrap();
    let provider = provider(&w.fx.ctx.pacer_home).unwrap();
    assert!(matches!(
        provider.resolve(&w.fx.ctx, ID),
        PolicyRole::NotPolicy
    ));
    w.host.shutdown().await;
}

/// A refused manifest counts only for a grant that may be a policy (TS `policyUnavailable`).
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_manifest_is_skipped_when_its_grant_says_it_is_no_policy() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    let provider = provider(&w.fx.ctx.pacer_home).unwrap();
    let mut other_host = support::manifest(ID);
    other_host["host"] = json!(">=99.0.0");
    for manifest in ["{not json".to_owned(), other_host.to_string()] {
        fs::write(w.dir.join("pacer-plugin.json"), manifest).unwrap();
        for (policy, skipped) in [
            (json!(false), true),
            (json!(true), false),
            (Value::Null, false),
        ] {
            let mut grant = json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": []});
            if !policy.is_null() {
                grant["policy"] = policy.clone();
            }
            edit_config(&w.fx.ctx, ID, Some(false), Some(Some(grant))).unwrap();
            let role = provider.resolve(&w.fx.ctx, ID);
            assert_eq!(matches!(role, PolicyRole::NotPolicy), skipped, "{policy}");
            assert_eq!(
                matches!(role, PolicyRole::Unavailable(_)),
                !skipped,
                "{policy}"
            );
        }
    }
    w.host.shutdown().await;
}

/// A stored grant under a bundled plugin's id is no policy, whatever its `policy` key says and
/// whether or not a folder of that name exists (TS `policyUnavailable` skips bundled rows). A real
/// policy plugin beside it still decides.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_for_a_bundled_id_never_closes_the_policy() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    let plain = json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": []});
    let marked =
        json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": [], "policy": true});
    for (id, grant) in [("pacer-notify", &plain), ("pacer-endpoints", &marked)] {
        edit_config(&w.fx.ctx, id, Some(false), Some(Some(grant.clone()))).unwrap();
    }
    let mut m = support::manifest("pacer-endpoints");
    m["contributes"] = json!({"policy": {}});
    w.fx.install_with("pacer-endpoints", m);
    let ctx = w.fx.ctx.clone();
    let apply = move || {
        let gate = pacer_lifecycle::policy::gate(&ctx);
        gate.apply(PolicyPoint::Delegate, &delegate_input(), Instant::now() + T)
    };
    let allowed = tokio::task::spawn_blocking(apply.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(allowed.policies, 1, "only fx-policy is asked");
    // The real policy plugin still closes it: by its veto, and when it cannot be verified.
    w.verdict(&json!({"verdict": "veto", "reason": "no"}));
    let error = tokio::task::spawn_blocking(apply.clone())
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(&error, PolicyRefusal::NotAllowed { plugin, .. } if plugin == ID),
        "{error:?}"
    );
    fs::remove_dir_all(&w.dir).unwrap();
    let error = tokio::task::spawn_blocking(apply)
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(&error, PolicyRefusal::NotAllowed { plugin, .. } if plugin == ID),
        "{error:?}"
    );
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_declare_policy_is_not_asked() {
    let w = world(&[], &[], "closed");
    let _guard = policy::register(&w.host);
    let mut m = support::manifest("fx-tools");
    m["contributes"] = json!({"mcpTools": []});
    w.fx.install_with("fx-tools", m);
    let provider = provider(&w.fx.ctx.pacer_home).unwrap();
    assert!(matches!(
        provider.resolve(&w.fx.ctx, "fx-tools"),
        PolicyRole::NotPolicy
    ));
    w.host.shutdown().await;
}

/// A task source and an event feed the tests control.
#[derive(Default)]
struct Fake {
    events: Mutex<Vec<Value>>,
    reads: Mutex<Vec<String>>,
}

impl Observations for Fake {
    fn task<'a>(&'a self, _: &'a Ctx, id: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        self.reads.lock().unwrap().push(id.to_owned());
        Box::pin(async move { Ok(json!({"task": {"id": id}})) })
    }

    fn tasks<'a>(
        &'a self,
        _: &'a Ctx,
        states: Option<Vec<String>>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.reads
            .lock()
            .unwrap()
            .push(format!("list {states:?} {limit}"));
        Box::pin(async move { Ok(json!({"tasks": []})) })
    }

    fn events(&self, _: &Ctx, cursor: u64) -> Result<EventBatch, String> {
        let events = self.events.lock().unwrap();
        let last = events
            .iter()
            .filter_map(|e| e["seq"].as_u64())
            .max()
            .unwrap_or(0);
        Ok(EventBatch {
            events: events
                .iter()
                .filter(|e| e["seq"].as_u64().is_some_and(|s| s > cursor))
                .cloned()
                .collect(),
            last,
            reset: false,
        })
    }
}

fn request(n: u32, method: &str, params: Value) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
    )
}

fn answers(w: &World) -> Vec<Value> {
    fs::read_to_string(w.dir.join("ans.txt"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

async fn call(
    w: &World,
    caller: Caller,
    method: &str,
) -> Result<Value, pacer_plugin_registry::CallError> {
    w.host
        .call_sealed(&w.fx.ctx, ID, method, json!({}), T, seal(caller))
        .await
}

fn seal(caller: Caller) -> CallSeal {
    CallSeal {
        caller,
        ..CallSeal::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn task_reads_are_for_a_granted_policy_call_and_nothing_else() {
    let w = world(&["tasks.read"], &["tasks.read"], "closed");
    let fake = Arc::new(Fake::default());
    w.host.set_observations(fake.clone());
    fs::write(
        w.dir.join("reqs.txt"),
        [
            request(1, "capability.tasks.read", json!({"id": "t-1"})),
            request(
                2,
                "capability.tasks.list",
                json!({"states": ["running"], "limit": 7}),
            ),
            request(3, "capability.tasks.read", json!({"id": ""})),
            request(4, "capability.tasks.list", json!({"limit": 501})),
            request(5, "capability.tasks.read", json!({"id": "t-1", "extra": 1})),
        ]
        .concat(),
    )
    .unwrap();
    call(&w, Caller::System, "policy.before").await.unwrap();
    let got = answers(&w);
    assert_eq!(got[0]["result"], json!({"task": {"id": "t-1"}}), "{got:?}");
    assert_eq!(got[1]["result"], json!({"tasks": []}));
    for bad in &got[2..] {
        assert_eq!(bad["error"]["data"]["code"], "invalid_input", "{bad}");
    }
    assert_eq!(
        fake.reads.lock().unwrap().clone(),
        ["t-1", "list Some([\"running\"]) 7"]
    );
    // The doctor's ping is admitted too; an ordinary call, or a task's own, is not.
    call(&w, Caller::Operator, "diagnostic.ping").await.unwrap();
    assert_eq!(answers(&w)[0]["result"], json!({"task": {"id": "t-1"}}));
    call(&w, Caller::Task, "policy.before").await.unwrap();
    assert_eq!(answers(&w)[0]["error"]["data"]["code"], "capability_denied");
    call(&w, Caller::System, "fx.run").await.unwrap();
    assert_eq!(answers(&w)[0]["error"]["data"]["code"], "capability_denied");
    let log = fs::read_to_string(w.fx.ctx.pacer_home.join("state/activity.jsonl")).unwrap();
    assert!(log.contains("tasks.read was denied"), "{log}");
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn task_reads_fail_closed_without_the_declaration_the_grant_the_feature_or_a_source() {
    let read = request(1, "capability.tasks.read", json!({"id": "t-1"}));
    let sub = request(2, "capability.events.subscribe", json!({"types": ["task"]}));
    type Case<'a> = (&'a str, &'a [&'a str], &'a [&'a str], Option<&'a str>, bool);
    let cases: [Case<'_>; 4] = [
        ("not declared", &[], &["tasks.read"], None, true),
        (
            "not negotiated",
            &["tasks.read"],
            &["tasks.read"],
            Some("[]"),
            true,
        ),
        ("no source", &["tasks.read"], &["tasks.read"], None, false),
        // Only tasks.read declared and granted: the subscription is refused, the read is not
        // (checked by the other test).
        (
            "events not declared",
            &["tasks.read"],
            &["tasks.read"],
            None,
            true,
        ),
    ];
    for (name, declared, granted, features, source) in cases {
        let w = world(declared, granted, "closed");
        if source {
            w.host.set_observations(Arc::new(Fake::default()));
        }
        if let Some(features) = features {
            fs::write(w.dir.join("features.txt"), features).unwrap();
        }
        fs::write(w.dir.join("reqs.txt"), format!("{read}{sub}")).unwrap();
        w.host
            .call_sealed(
                &w.fx.ctx,
                ID,
                "policy.before",
                json!({}),
                T,
                seal(Caller::System),
            )
            .await
            .unwrap();
        let got = answers(&w);
        // "events not declared" still answers the read; everything else is denied.
        let denied = if name == "events not declared" {
            &got[1..]
        } else {
            &got[..]
        };
        assert!(!denied.is_empty(), "{name}: {got:?}");
        for answer in denied {
            assert_eq!(
                answer["error"]["data"]["code"], "capability_denied",
                "{name}: {answer}"
            );
        }
        w.host.shutdown().await;
    }
    // A capability declared but not granted keeps the plugin from running at all.
    let w = world(&["tasks.read"], &[], "closed");
    let err = w
        .host
        .call_sealed(
            &w.fx.ctx,
            ID,
            "policy.before",
            json!({}),
            T,
            seal(Caller::System),
        )
        .await
        .unwrap_err();
    assert!(err.message().contains("needs a grant"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_subscription_delivers_future_events_and_ends_with_its_plugin() {
    let w = world(
        &["tasks.read", "events.subscribe"],
        &["tasks.read", "events.subscribe"],
        "closed",
    );
    let fake = Arc::new(Fake::default());
    fake.events
        .lock()
        .unwrap()
        .push(json!({"seq": 5, "at": 1.0, "type": "task", "data": {"id": "old"}}));
    w.host.set_observations(fake.clone());
    fs::write(
        w.dir.join("reqs.txt"),
        [
            request(1, "capability.events.subscribe", json!({"types": ["task"]})),
            request(
                2,
                "capability.events.subscribe",
                json!({"types": ["task", "task"]}),
            ),
            request(3, "capability.events.subscribe", json!({"types": ["nope"]})),
            request(4, "capability.events.subscribe", json!({"types": []})),
        ]
        .concat(),
    )
    .unwrap();
    w.host
        .call_sealed(
            &w.fx.ctx,
            ID,
            "policy.before",
            json!({}),
            T,
            seal(Caller::System),
        )
        .await
        .unwrap();
    let got = answers(&w);
    assert_eq!(got[0]["result"]["ok"], true, "{got:?}");
    assert!(
        got[0]["result"]["readOwner"]
            .as_str()
            .unwrap()
            .starts_with("pro_")
    );
    for bad in &got[1..] {
        assert_eq!(bad["error"]["data"]["code"], "invalid_input", "{bad}");
    }
    // Events after the subscription: the old one is not replayed; a type not asked for is
    // not delivered.
    {
        let mut events = fake.events.lock().unwrap();
        events.push(json!({"seq": 6, "at": 2.0, "type": "pause", "data": {}}));
        events.push(json!({"seq": 7, "at": 3.0, "type": "task", "data": {"id": "new"}}));
    }
    let file = w.dir.join("events.txt");
    for _ in 0..100 {
        if fs::read_to_string(&file).is_ok_and(|t| t.contains("\"new\"")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let text = fs::read_to_string(&file).unwrap_or_default();
    assert!(text.contains("\"id\":\"new\""), "{text}");
    assert!(!text.contains("old") && !text.contains("pause"), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    // Disabling the plugin ends the subscription with the child.
    edit_config(&w.fx.ctx, ID, Some(true), None).unwrap();
    w.host.snapshot(&w.fx.ctx).unwrap();
    // The positive signal: the child is gone (the feed ends with it).
    let pid: i32 = fs::read_to_string(w.dir.join("pid.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut gone = false;
    for _ in 0..200 {
        if !pacer_exec::procs::lookup(pid).is_some_and(|p| !p.is_dead()) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "the disabled plugin is still running");
    fake.events
        .lock()
        .unwrap()
        .push(json!({"seq": 8, "at": 4.0, "type": "task", "data": {"id": "later"}}));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let text = fs::read_to_string(&file).unwrap_or_default();
    assert!(!text.contains("later"), "{text}");
    w.host.shutdown().await;
}
