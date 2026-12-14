#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The ssh argv matches the TypeScript `plugins/pacer-ssh/probe.ts` byte for byte.
//! `golden/argv.json` was produced by that code with a fixed nonce and control path.

use pacer_ssh::{HostTarget, Op};
use serde_json::Value;

fn s(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}

fn op(v: &Value) -> Op {
    match v["kind"].as_str().unwrap() {
        "probe" => Op::Probe,
        "check_repo" => Op::CheckRepo {
            path: s(&v["path"]),
        },
        "check_home" => Op::CheckHome {
            path: s(&v["path"]),
        },
        "clone" => Op::Clone {
            path: s(&v["path"]),
            url: s(&v["url"]),
        },
        "identity" => Op::SetIdentity {
            path: s(&v["path"]),
            name: s(&v["name"]),
            email: s(&v["email"]),
        },
        "clean" => Op::Clean {
            worktree: s(&v["worktree"]),
            run_dir: s(&v["run_dir"]),
            checkout: s(&v["checkout"]),
            task: s(&v["task"]),
            delete_branch: s(&v["delete_branch"]),
            force: v["force"].as_bool().unwrap(),
        },
        "question" => Op::Question { dir: s(&v["dir"]) },
        "usage" => Op::CodexUsage {
            home: v["home"].as_str().map(str::to_owned),
        },
        "binary_check" => Op::BinaryCheck {
            hash: s(&v["hash"]),
        },
        "binary_upload" => Op::BinaryUpload {
            hash: s(&v["hash"]),
        },
        "bundle_out" => Op::BundleOut {
            repo: s(&v["repo"]),
            base: s(&v["base"]),
            branch: s(&v["branch"]),
        },
        "session_pipe" => Op::SessionPipe { dir: s(&v["dir"]) },
        other => panic!("unknown case {other}"),
    }
}

#[test]
fn every_operation_builds_the_typescript_argv() {
    let golden: Value = serde_json::from_str(include_str!("golden/argv.json")).unwrap();
    let target = HostTarget::new("box", golden["target"].as_str().unwrap()).unwrap();
    let control = golden["control_path"].as_str().unwrap();
    let nonce = golden["nonce"].as_str().unwrap();
    let cases = golden["cases"].as_object().unwrap();
    assert_eq!(cases.len(), 14);
    for (name, case) in cases {
        let op = op(&case["op"]);
        let argv = op
            .argv(&target, control, op.needs_nonce().then_some(nonce))
            .unwrap();
        let want: Vec<String> = case["argv"].as_array().unwrap().iter().map(s).collect();
        assert_eq!(argv, want, "{name}");
    }
}
