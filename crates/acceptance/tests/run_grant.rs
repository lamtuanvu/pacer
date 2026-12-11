#![allow(clippy::unwrap_used)]
//! A dead run credential is refused at the native HTTP gate, before operation dispatch.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn expired_revoked_unknown_and_malformed_run_credentials_get_403() {
    let sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    // Any workflow read initializes the pinned schema without launching an agent.
    assert_eq!(sb.http(&service, "run.list", json!({})).status, 200);
    let source = "id: grant-gate\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Continue?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";
    assert_eq!(
        sb.http(&service, "workflow.add", json!({"source":source}))
            .status,
        200
    );
    let started = sb.http(
        &service,
        "run.start",
        json!({"workflow":"grant-gate", "repo":sb.repo(), "brief":"Wait at a human step"}),
    );
    assert_eq!(started.status, 200, "{}", started.body);
    let run = started.json()["result"]["id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute("INSERT INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES ('turn', ?, 'claude-code', 'running', 1, 9.0e15)", [&run]).unwrap();
    for (digit, expires, revoked) in [('a', 1.0, 0), ('b', 9.0e15, 1)] {
        let token = format!("prg_{}", digit.to_string().repeat(64));
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        db.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn', 0, ?, ?, 'run', ?)", rusqlite::params![hash, expires, revoked, run]).unwrap();
        for op in ["run.get", "task.review", "config.get"] {
            let reply = sb.http_with_token(&service, &token, op, json!({"id":"other"}));
            assert_eq!(reply.status, 403, "{op}: {}", reply.body);
        }
    }
    for token in [format!("prg_{}", "c".repeat(64)), "prg_bad".to_owned()] {
        let reply = sb.http_with_token(&service, &token, "run.get", json!({"id":"other"}));
        assert_eq!(reply.status, 403, "{}", reply.body);
    }
}
