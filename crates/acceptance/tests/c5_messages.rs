#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

#[test]
fn messages_keep_the_senders_local_identity_and_timeout_exits_two() {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
    let out = sb.cli(&[
        "msg",
        "send",
        "external:c5-reader",
        "hello",
        "--request-id",
        "c5-send",
        "--json",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    let sent: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        sent["message"]["from"]
            .as_str()
            .unwrap()
            .contains("c5-sender"),
        "{sent}"
    );
    let waited = sb.cli(&[
        "msg",
        "send",
        "external:c5-reader",
        "no reply",
        "--wait",
        "--timeout",
        "1",
        "--json",
    ]);
    assert_eq!(waited.code, 2, "{waited:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&waited.stdout).unwrap_or_else(|e| panic!("{e}: {waited:?}"))
            ["reply"]["timedOut"],
        true
    );
    let log = sb.cli(&["msg", "inbox", "--json"]);
    assert_eq!(log.code, 0, "{log:?}");
    let policy = sb.cli(&["msg", "policy", "--json"]);
    assert_eq!(policy.code, 0, "{policy:?}");
}

#[test]
fn watch_drains_a_finished_tasks_log_then_settles() {
    let sb = Sandbox::new(Opts::core_off());
    let id = "t-20261214-000000-c501";
    let dir = sb.scratch("finished-run");
    std::fs::write(dir.join("stdout"), "watch evidence\n").unwrap();
    std::fs::write(dir.join("stderr"), "").unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"title":"watch","state":"done","createdAt":1000,"updatedAt":1000,"brief":{"goal":"watch","repo":sb.repo()},"attempts":[],"run":{"dir":dir,"attempt":1},"summary":"finished"}),1000.0).unwrap();
    let out = sb.cli(&["watch", id, "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let events: Vec<Value> = out
        .stdout
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(events.first().unwrap()["type"], "state");
    assert!(
        events.iter().any(|e| e["type"] == "output"
            && e["text"]
                .as_str()
                .is_some_and(|s| s.contains("watch evidence"))),
        "{events:?}"
    );
    assert_eq!(events.last().unwrap()["type"], "settled");
    let tree = sb.cli(&["tree", id, "--json"]);
    assert_eq!(tree.code, 0, "{tree:?}");
    assert!(tree.stdout.contains(id));
}
