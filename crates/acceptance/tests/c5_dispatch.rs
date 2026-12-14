#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
#[path = "support/c5_oracle.rs"]
mod oracle;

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
fn wait_preserves_the_typescript_single_result_and_text_contract() {
    let mut sb = Sandbox::new(Opts::core_on());
    let source = oracle::ts_core(&mut sb);
    let id = "t-20261214-000000-c502";
    let task = json!({"id":id,"rev":1,"title":"wait oracle","state":"done","createdAt":1000,"updatedAt":1000,"brief":{"goal":"wait oracle","repo":sb.repo()},"attempts":[],"result":{"summary":"oracle finished","report":"oracle finished"}});
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(&task, 1000.0)
        .unwrap();
    for json in [false, true] {
        let mut args = vec!["wait", id];
        if json {
            args.push("--json");
        }
        let mut oracle_args = vec![source.as_str()];
        oracle_args.extend(args.iter().copied());
        let oracle = sb.run_on_path(oracle::bun().to_str().unwrap(), &oracle_args);
        assert_eq!(oracle.code, 0, "{oracle:?}");
        let native = sb.cli(&args);
        assert_eq!(native.code, oracle.code, "{native:?}");
        assert_eq!(native.stdout, oracle.stdout, "{native:?}");
        if json {
            let value: Value = serde_json::from_str(&native.stdout).unwrap();
            assert_eq!(value["task_id"], id);
        }
    }
}
