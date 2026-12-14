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
    for args in [vec!["doctor", "--json"], vec!["doctor", "clean", "box"]] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.stdout, format!("{}\n", args.join("\n")), "{out:?}");
    }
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
