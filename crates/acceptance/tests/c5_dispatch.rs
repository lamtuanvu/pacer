#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

#[test]
fn doctor_dispatch_does_not_route_host_verbs() {
    let mut sb = Sandbox::new(Opts::core_on());
    // A command stand-in proves argv dispatch without running setup effects.
    let core = sb.scratch("doctor-core").join("core");
    std::fs::write(&core, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&core, std::fs::Permissions::from_mode(0o755)).unwrap();
    sb.set_env("PACER_CORE_ARGV", &json!([core]).to_string());
    // S4.9's reviewed native doctor owns this verb with either core mode. A
    // missing strategy fails its native check; `clean` is usage, never host cleanup.
    let out = sb.cli(&["doctor", "--json"]);
    assert_eq!(out.code, 1, "{out:?}");
    let checks: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .any(|check| { check["name"] == "Strategy" && check["level"] == "fail" }),
        "{out:?}"
    );
    let out = sb.cli(&["doctor", "clean", "box"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        out.stderr.contains("usage: pacer doctor [--json]"),
        "{out:?}"
    );
}

#[test]
fn wait_prints_the_single_result_text_and_json_contract() {
    // The TypeScript `wait` verb was the oracle for this contract until S1.18d removed it; the expected
    // text below is what it printed for this task.
    let sb = Sandbox::new(Opts::core_on());
    let id = "t-20261214-000000-c502";
    let task = json!({"id":id,"rev":1,"title":"wait oracle","state":"done","createdAt":1000,"updatedAt":1000,"brief":{"goal":"wait oracle","repo":sb.repo()},"attempts":[],"result":{"summary":"oracle finished","report":"oracle finished"}});
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(&task, 1000.0)
        .unwrap();
    let text = sb.cli(&["wait", id]);
    assert_eq!(text.code, 0, "{text:?}");
    let expected = format!(
        "{id}  done  executor: -\ngoal: wait oracle\nrepo: {}\nfiles:\n(none)\nreport:\noracle finished\n",
        sb.repo().display()
    );
    assert_eq!(text.stdout, expected);
    let json_out = sb.cli(&["wait", id, "--json"]);
    assert_eq!(json_out.code, 0, "{json_out:?}");
    let value: Value = serde_json::from_str(&json_out.stdout).unwrap();
    assert_eq!(value["task_id"], id);
    assert_eq!(value["state"], "done");
}
