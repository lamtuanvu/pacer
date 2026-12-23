#![allow(clippy::unwrap_used)]
//! A dead run credential is refused at the native HTTP gate, before operation dispatch.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn expired_revoked_unknown_and_malformed_run_credentials_get_401() {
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
            assert_eq!(reply.status, 401, "{op}: {}", reply.body);
        }
    }
    for token in [format!("prg_{}", "c".repeat(64)), "prg_bad".to_owned()] {
        let reply = sb.http_with_token(&service, &token, "run.get", json!({"id":"other"}));
        assert_eq!(reply.status, 401, "{}", reply.body);
    }
}

fn runs(sb: &Sandbox, service: &pacer_acceptance::Service) -> (String, String) {
    let source = "id: scoped-grant\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Continue?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";
    assert_eq!(
        sb.http(service, "workflow.add", json!({"source":source}))
            .status,
        200
    );
    let start = || {
        let r = sb.http(
            service,
            "run.start",
            json!({"workflow":"scoped-grant","repo":sb.repo(),"brief":"wait"}),
        );
        assert_eq!(r.status, 200, "{}", r.body);
        r.json()["result"]["id"].as_str().unwrap().to_owned()
    };
    (start(), start())
}

fn live_token(db: &rusqlite::Connection, run: &str) -> String {
    let token = format!("prg_{}", "d".repeat(64));
    db.execute("INSERT INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES ('scope-turn', ?, 'claude-code', 'running', 1, 9.0e15)", [run]).unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'scope-turn',0,9.0e15,'run',?)", rusqlite::params![format!("{:x}", Sha256::digest(token.as_bytes())), run]).unwrap();
    token
}

#[test]
fn live_run_grant_reviews_only_its_own_tree_and_cannot_retry_over_http_and_stdio() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (own, foreign) = runs(&sb, &service);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let token = live_token(&db, &own);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let ids = ["t-20261211-000000-aabb", "t-20261211-000001-aacc"];
    for (run, id) in [(&own, ids[0]), (&foreign, ids[1])] {
        store.insert(&json!({"id":id,"rev":1,"state":"done","kind":"debug","brief":{"repo":sb.repo(),"goal":"review"},"createdAt":1,"attempts":[],"result":{"status":"done","report":"ok","files":""}}), 1.0).unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES (?,'review',1,'',?,'done',1,1)", rusqlite::params![run,id]).unwrap();
    }
    for (id, verdict) in [(ids[1], "accept"), (ids[0], "retry")] {
        let r = sb.http_with_token(
            &service,
            &token,
            "task.review",
            json!({"id":id,"verdict":verdict,"executor":"codex"}),
        );
        assert_eq!(r.status, 403, "{}", r.body);
    }
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_ROLE", "orchestrator");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let refused = rpc.call("task.review", json!({"id":ids[1],"verdict":"accept"}));
    assert!(refused.get("error").is_some(), "{refused}");
    let r = sb.http_with_token(
        &service,
        &token,
        "task.review",
        json!({"id":ids[0],"verdict":"accept"}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!sb.marker_present());
}

#[test]
fn participants_fail_closed_on_unresolved_foreign_project_and_only_people_get_decisions() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (own, foreign) = runs(&sb, &service);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let token = live_token(&db, &own);
    db.execute("UPDATE workflow_runs SET project_key = 'unresolved'", [])
        .unwrap();
    db.execute("INSERT INTO workflow_decisions(id,run_id,step_id,attempt,actor,kind,choice,reason,at) VALUES ('d',?,'q',1,'person','test','yes','because',1)", [&own]).unwrap();
    let person = sb.http(&service, "run.get", json!({"id":own})).json();
    assert_eq!(person["result"]["decisions"].as_array().unwrap().len(), 1);
    let grant = sb.http_with_token(&service, &token, "run.get", json!({"id":own}));
    assert_eq!(grant.status, 200, "{}", grant.body);
    assert!(grant.json()["result"].get("decisions").is_none());
    let mut person_rpc = sb.stdio();
    person_rpc.call("hello", json!({"protocol":3}));
    let person_read = person_rpc.call("run.get", json!({"id":own}));
    assert_eq!(
        person_read["result"]["decisions"].as_array().unwrap().len(),
        1
    );
    drop(person_rpc);
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_ROLE", "orchestrator");
    let mut grant_rpc = sb.stdio();
    grant_rpc.call("hello", json!({"protocol":3}));
    let grant_read = grant_rpc.call("run.get", json!({"id":own}));
    assert!(grant_read.get("error").is_none(), "{grant_read}");
    assert!(grant_read["result"].get("decisions").is_none());
    drop(grant_rpc);
    sb.set_env("PACER_RUN_GRANT", "");
    // Ambient participant at the stdio door: stored tree identity, never a cwd project guess.
    db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES (?,'worker',1,'','worker','done',1,1)", [&own]).unwrap();
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", "worker");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let own_read = rpc.call("run.get", json!({"id":own}));
    assert!(own_read.get("error").is_none(), "{own_read}");
    assert!(own_read["result"].get("decisions").is_none());
    let refused = rpc.call("run.get", json!({"id":foreign}));
    assert!(
        refused
            .to_string()
            .contains("project identity is unresolved"),
        "{refused}"
    );
    assert!(refused.to_string().contains("unknown run"), "{refused}");
    assert!(!sb.marker_present());
}

#[cfg(feature = "test-seams")]
fn launch_sandbox() -> Sandbox {
    use std::fs;
    let sb = Sandbox::new(Opts { strategy_yaml: Some("planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n".into()), ..Opts::core_off() });
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}

#[cfg(feature = "test-seams")]
fn install_launch_stub(sb: &Sandbox, port: u16, worker: bool) -> std::path::PathBuf {
    let dir = sb.scratch("launch-evidence");
    let log = dir.join("launches.jsonl");
    let py = dir.join("agent.py");
    // This stub calls the public HTTP door using only the credential the runner gave it.
    let source = r#"import os, sys, json, urllib.request, subprocess
args = sys.argv[1:]
def emit(v):
 print(json.dumps(v), flush=True)
def call(op, payload, token):
 req = urllib.request.Request('http://127.0.0.1:PORT/v3/ops/' + op, data=json.dumps(payload).encode(), headers={'Authorization':'Bearer '+token,'Content-Type':'application/json','Origin':'http://127.0.0.1:PORT','X-Pacer-Client':'cli'})
 with urllib.request.urlopen(req, timeout=10) as r: return json.load(r)
for line in sys.stdin:
 msg = json.loads(line)
 if msg.get('type') == 'control_request':
  emit({'type':'control_response','response':{'subtype':'success','request_id':msg['request_id'],'response':{}}})
 if msg.get('type') != 'user': continue
 resumed = '--resume' in args
 session = args[args.index('--resume' if resumed else '--session-id')+1] if resumed or '--session-id' in args else 'stub-worker'
 token = os.environ.get('PACER_RUN_GRANT' if not WORKER else 'PACER_ENFORCEMENT_TOKEN','')
 if os.environ.get('PACER_STUB_AMBIENT') == '1':
  requests = [{'jsonrpc':'2.0','id':1,'method':'hello','params':{'protocol':3}}, {'jsonrpc':'2.0','id':2,'method':'step.result','params':{'result':{'ambient':True}}}]
  out = subprocess.run([BINARY, 'api', '--stdio'], input=''.join(json.dumps(r)+'\n' for r in requests), text=True, capture_output=True, timeout=15)
  replies = [json.loads(line) for line in out.stdout.splitlines()]
  result = next(r for r in replies if r.get('id') == 2)
  assert 'error' not in result, result
 else:
  result = call('step.result', {'result':{'ok':True}}, token) if WORKER or (os.environ.get('PACER_STUB_STEP_RESULT') == '1' and (not resumed or os.environ.get('PACER_STUB_RESUME_OK') == '1')) else call('run.list', {}, token)
 with open(LOG, 'a') as f: f.write(json.dumps({'args':args,'resumed':resumed,'session':session,'credential':token[:4],'result':result,'prompt':msg})+'\n')
 if resumed and os.environ.get('PACER_STUB_RESUME_OK') != '1':
  refusal = {'type':'result','is_error':True,'subtype':'error_during_execution','errors':['No conversation found with session ID: '+session]}
  if os.environ.get('PACER_STUB_REFUSAL_STDERR') == '1': print(json.dumps(refusal), file=sys.stderr, flush=True)
  else: emit(refusal)
  sys.exit(1)
 emit({'type':'system','subtype':'init','session_id':session})
 emit({'type':'result','subtype':'success','is_error':False,'result':'done'})
 break
"#;
    let source = source
        .replace("PORT", &port.to_string())
        .replace("WORKER", if worker { "True" } else { "False" })
        .replace(
            "BINARY",
            &serde_json::to_string(
                &std::env::current_exe()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("pacer-test-seams")
                    .to_string_lossy(),
            )
            .unwrap(),
        )
        .replace(
            "LOG",
            &serde_json::to_string(&log.to_string_lossy()).unwrap(),
        );
    std::fs::write(&py, source).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    // The host's own canary (certification of strict work, A3c) and the version read go to the
    // stub Claude, which runs the real guard hook; the attempt itself goes to the script above.
    sb.stub_script("claude", &format!("#!/bin/sh\nif [ -n \"$PACER_CANARY_MARKER\" ]; then exec '{}' \"$@\"; fi\ncase \"$*\" in\n *--version*) exec '{}' \"$@\" ;;\n *stream-json*) exec /usr/bin/python3 '{}' \"$@\" ;;\n *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n", env!("CARGO_BIN_EXE_pacer-stub-claude"), env!("CARGO_BIN_EXE_pacer-stub-claude"), py.display()));
    log
}

#[cfg(feature = "test-seams")]
fn launch_rows(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(feature = "test-seams")]
#[test]
fn planner_switch_and_typed_resume_refusal_launch_fresh_handover_once() {
    use std::time::Duration;
    for (switching, stderr_refusal) in [(true, false), (false, false), (false, true)] {
        let mut sb = launch_sandbox();
        sb.set_env("PACER_STUB_STEP_RESULT", "1");
        if stderr_refusal {
            sb.set_env("PACER_STUB_REFUSAL_STDERR", "1");
        }
        let service = sb.serve();
        let log = install_launch_stub(&sb, service.port, false);
        let certified = sb.certify(&service, "claude-code");
        assert_eq!(
            certified.code, 0,
            "{}{}",
            certified.stdout, certified.stderr
        );
        let (run, _) = runs(&sb, &service);
        let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let definition = json!({"id":"handover-owner","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"Complete the owning step"},"pause":{"type":"human","decision":"must","question":{"text":"Wait?","kind":"yes_no"}}},"edges":[{"from":"work","to":"pause"}]});
        db.execute("INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('handover-owner',1,'',?,1)", [definition.to_string()]).unwrap();
        db.execute(
            "UPDATE workflow_runs SET workflow='handover-owner' WHERE id=?",
            [&run],
        )
        .unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at) VALUES (?,'work',1,'','running',1)", [&run]).unwrap();
        db.execute("UPDATE workflow_runs SET planner='claude-code', session_id='old-session', pending_planner=? WHERE id=?", rusqlite::params![if switching {Some("claude-code")} else {None}, run]).unwrap();
        std::fs::create_dir_all(sb.pacer_home().join("planner-sessions")).unwrap();
        std::fs::write(
            sb.pacer_home().join("planner-sessions/old-session"),
            "resumable\n",
        )
        .unwrap();
        db.execute("INSERT INTO workflow_turns(id,run_id,planner,session_id,status,started_at,deadline) VALUES ('prior',?,?,'old-session','done',1,2)", rusqlite::params![run, if switching {"codex"} else {"claude-code"}]).unwrap();
        db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('launch-turn',?,'claude-code','starting',3,9e15)", [&run]).unwrap();
        db.execute_batch("COMMIT").unwrap();
        assert!(
            sb.wait_until(Duration::from_secs(40), || db
                .query_row(
                    "SELECT status='done' FROM workflow_turns WHERE id='launch-turn'",
                    [],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()),
            "turn failed: {:?}; launches: {:?}; tasks: {:?}; logs: {}",
            db.query_row(
                "SELECT status,reason,task_id FROM workflow_turns WHERE id='launch-turn'",
                [],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?
                ))
            )
            .unwrap(),
            launch_rows(&log),
            db.query_row("SELECT group_concat(record) FROM tasks", [], |r| r
                .get::<_, Option<String>>(0))
                .unwrap(),
            launch_logs(&sb)
        );
        let rows = launch_rows(&log);
        assert_eq!(rows.len(), if switching { 1 } else { 2 }, "{rows:?}");
        assert_eq!(rows[0]["resumed"], !switching);
        let fresh = rows.last().unwrap();
        assert_eq!(fresh["resumed"], false);
        assert_eq!(fresh["credential"], "prg_");
        let result: String = db
            .query_row(
                "SELECT result FROM workflow_steps WHERE run_id=? AND step_id='work'",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result).unwrap(),
            json!({"ok":true})
        );
        assert_ne!(fresh["session"], "old-session");
        assert!(fresh["prompt"].to_string().contains("planner handover"));
        let stored: String = db
            .query_row(
                "SELECT session_id FROM workflow_runs WHERE id=?",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fresh["session"], stored);
        let live: i64 = db
            .query_row(
                "SELECT count(*) FROM work_grants WHERE kind='run' AND revoked=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live, 0);
        assert!(!sb.marker_present());
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn workflow_step_attempt_credential_reports_result_and_ends_run() {
    use std::time::Duration;
    let sb = launch_sandbox();
    let path = sb.pacer_home().join("strategy.yaml");
    let strategy = std::fs::read_to_string(&path)
        .unwrap()
        .replace("planner: claude-code", "planner: codex")
        .replace(
            "accounts:\n",
            "accounts:\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n",
        );
    std::fs::write(path, strategy).unwrap();
    sb.stub("codex", pacer_acceptance::Recipe::Ok);
    let service = sb.serve();
    let log = install_launch_stub(&sb, service.port, true);
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let source = "id: credential-step\nversion: 1\nentry: work\nsteps:\n  work:\n    type: agent\n    kind: research\n    code: false\n    prompt: report result\n  next:\n    type: agent\n    kind: research\n    code: false\n    prompt: report next result\n  done:\n    type: end\nedges:\n  - [work, next]\n  - [next, done]\n";
    assert_eq!(
        sb.http(&service, "workflow.add", json!({"source":source}))
            .status,
        200
    );
    let started = sb.http(
        &service,
        "run.start",
        json!({"workflow":"credential-step","repo":sb.repo(),"brief":"report"}),
    );
    assert_eq!(started.status, 200, "{}", started.body);
    let run = started.json()["result"]["id"].as_str().unwrap().to_owned();
    assert!(
        sb.wait_until(Duration::from_secs(40), || sb
            .http(&service, "run.get", json!({"id":run}))
            .json()["result"]["run"]["status"]
            == "done"),
        "{}; {:?}",
        sb.http(&service, "run.get", json!({"id":run})).body,
        launch_rows(&log)
    );
    let rows = launch_rows(&log);
    assert_eq!(rows.len(), 2, "both steps must launch and report: {rows:?}");
    assert!(rows.iter().all(|row| row["credential"] == "pet_"));
    assert!(!sb.marker_present());
}

#[cfg(feature = "test-seams")]
fn launch_logs(sb: &Sandbox) -> String {
    std::fs::read_dir(sb.home().parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("stderr-serve"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(feature = "test-seams")]
#[test]
fn legacy_plain_workflow_steps_launch_and_report_with_ambient_identity() {
    use std::time::Duration;
    for plain_work in [false, true] {
        let mut sb = launch_sandbox();
        let path = sb.pacer_home().join("strategy.yaml");
        let strategy = std::fs::read_to_string(&path)
            .unwrap()
            .replace("planner: claude-code", "planner: codex")
            .replace(
                "accounts:\n",
                "accounts:\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n",
            );
        std::fs::write(path, strategy).unwrap();
        sb.stub("codex", pacer_acceptance::Recipe::Ok);
        sb.set_env("PACER_STUB_AMBIENT", "1");
        let service = sb.serve();
        let log = install_launch_stub(&sb, service.port, true);
        let (run, _) = runs(&sb, &service);
        let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
        let id = "t-20261211-000005-abcd";
        let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
        // A TS-era task: workflowStep does not imply strict managed work.
        db.execute(
            "UPDATE workflow_steps SET status='running', task_id=? WHERE run_id=?",
            rusqlite::params![id, run],
        )
        .unwrap();
        if plain_work {
            pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
            db.execute("INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options) VALUES (?,NULL,?,0,?)", rusqlite::params![id,id,json!({"delegationEnforcement":"plain","allowDelegation":false}).to_string()]).unwrap();
        }
        store.insert(&json!({"id":id,"rev":1,"state":"queued","kind":"research","workflowStep":true,"requestedExecutor":"claude-code","worktreeMode":"current","worktreeReason":"legacy fixture","brief":{"repo":sb.repo(),"goal":"report legacy result"},"createdAt":1,"attempts":[],"queue":{"reason":"no_slot","since":1}}),1.0).unwrap();
        assert!(
            sb.wait_until(Duration::from_secs(40), || db
                .query_row(
                    "SELECT result IS NOT NULL FROM workflow_steps WHERE task_id=?",
                    [id],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()
                && launch_rows(&log).len() == 1),
            "{}; {:?}",
            launch_logs(&sb),
            store.read(id).unwrap()
        );
        // step.result commits before the stub appends its HTTP response to the log.
        assert!(sb.wait_until(Duration::from_secs(5), || launch_rows(&log).len() == 1));
        let rows = launch_rows(&log);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["credential"], "");
        assert_eq!(
            rows[0]["result"]["result"]["result"]["ambient"], true,
            "{rows:?}"
        );
        assert!(!sb.marker_present());
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn ordinary_first_and_successfully_resumed_turns_receive_current_inputs_and_report_step_result() {
    use std::time::Duration;
    let mut sb = launch_sandbox();
    sb.set_env("PACER_STUB_RESUME_OK", "1");
    sb.set_env("PACER_STUB_STEP_RESULT", "1");
    let service = sb.serve();
    let log = install_launch_stub(&sb, service.port, false);
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let (run, _) = runs(&sb, &service);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let definition = json!({"id":"planner-inputs","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"Follow definition instructions {{brief}}"},"pause":{"type":"human","decision":"must","question":{"text":"Wait?","kind":"yes_no"}}},"edges":[{"from":"work","to":"pause"}]});
    db.execute("INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('planner-inputs',1,'',?,1)", [definition.to_string()]).unwrap();
    db.execute(
        "UPDATE workflow_runs SET workflow='planner-inputs', planner='claude-code' WHERE id=?",
        [&run],
    )
    .unwrap();
    db.execute(
        "UPDATE workflow_steps SET status='done', advanced_at=1 WHERE run_id=?",
        [&run],
    )
    .unwrap();
    for (n, resumed) in [(1, false), (2, true)] {
        let turn = format!("ordinary-{n}");
        let question = format!("q_answer{n}");
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        db.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,text,answer_type,blocks,answerer,status,rev,created_at,answer,chain) VALUES (?,?,'work',?,'orchestrator','Fresh question','text','step','person','answered',2,1,?,'[]')", rusqlite::params![question,run,n,format!("\"fresh-answer-{n}\"")]).unwrap();
        db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person,turn_id) VALUES (?,'question',?,1,1,?)", rusqlite::params![run,question,turn]).unwrap();
        // Seed the W5-owned step/turn boundary (public turn creation is outside W6).
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at) VALUES (?,'work',?,'','running',?)", rusqlite::params![run,n,n]).unwrap();
        db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES (?,?,'claude-code','starting',?,9e15)", rusqlite::params![turn,run,n]).unwrap();
        db.execute_batch("COMMIT").unwrap();
        assert!(
            sb.wait_until(Duration::from_secs(40), || db
                .query_row(
                    "SELECT status='done' FROM workflow_turns WHERE id=?",
                    [&turn],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()),
            "{}; {:?}; {:?}; {:?}",
            launch_logs(&sb),
            launch_rows(&log),
            db.query_row("SELECT group_concat(record) FROM tasks", [], |r| r
                .get::<_, Option<String>>(0))
                .unwrap(),
            db.query_row(
                "SELECT status,reason FROM workflow_turns WHERE id=?",
                [&turn],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            )
            .unwrap()
        );
        let rows = launch_rows(&log);
        assert_eq!(rows.len(), n as usize, "{rows:?}");
        let row = rows.last().unwrap();
        assert_eq!(row["resumed"], resumed);
        let prompt = row["prompt"].to_string();
        for expected in [
            "You are the orchestrator",
            "Follow definition instructions",
            "wake-up question",
            &format!("fresh-answer-{n}"),
            "pacer step result",
        ] {
            assert!(prompt.contains(expected), "missing {expected}: {prompt}");
        }
        assert!(!prompt.contains("planner handover"), "{prompt}");
        let result: String = db
            .query_row(
                "SELECT result FROM workflow_steps WHERE run_id=? AND step_id='work' AND attempt=?",
                rusqlite::params![run, n],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result).unwrap(),
            json!({"ok":true})
        );
        db.execute(
            "UPDATE workflow_steps SET status='done', advanced_at=1 WHERE run_id=?",
            [&run],
        )
        .unwrap();
        db.execute(
            "UPDATE workflow_wakeups SET done_at=2 WHERE run_id=?",
            [&run],
        )
        .unwrap();
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn persisted_planner_admission_waits_when_drain_wins_recovery_order() {
    use std::time::{Duration, Instant};
    let mut sb = launch_sandbox();
    sb.set_env("PACER_STUB_STEP_RESULT", "1");
    let service = sb.serve();
    let (run, _) = runs(&sb, &service);
    let pause = sb.pacer_home().join("state/pause.json");
    std::fs::write(
        &pause,
        r#"{"until":null,"reason":"admission fixture","by":"test"}"#,
    )
    .unwrap();
    // Use actual admission and its durable request-id record, then reproduce the
    // engine's trusted creation metadata at the commit-before-attachment boundary.
    let admitted = sb.http(&service, "task.delegate", json!({"request_id":format!("workflow/{run}/replay-turn/turn"),"kind":"research","repo":sb.repo(),"goal":"recover owed planner turn","interactive":false,"worktree":"current","worktree_reason":"planner turn","dispatch":{"allowDelegation":false}}));
    assert_eq!(admitted.status, 200, "{}", admitted.body);
    let task = admitted.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let definition = json!({"id":"replay-planner","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"Report recovery"},"pause":{"type":"human","decision":"must","question":{"text":"Wait?","kind":"yes_no"}}},"edges":[{"from":"work","to":"pause"}]});
    db.execute("INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('replay-planner',1,'',?,1)", [definition.to_string()]).unwrap();
    db.execute(
        "UPDATE workflow_runs SET workflow='replay-planner',planner='claude-code' WHERE id=?",
        [&run],
    )
    .unwrap();
    db.execute(
        "UPDATE workflow_steps SET status='done',advanced_at=1 WHERE run_id=?",
        [&run],
    )
    .unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at) VALUES (?,'work',1,'','running',1)", [&run]).unwrap();
    // Delay workflow replay, so the independent drain deterministically runs first.
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,session_id,status,started_at,deadline) VALUES ('replay-turn',?,'claude-code','crash-session','running',1,9e15)", [&run]).unwrap();
    db.execute_batch("COMMIT").unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let rev = store.read(&task).unwrap().unwrap()["rev"].as_i64().unwrap();
    store
        .update(&task, rev, 2.0, |t| {
            t["kind"] = json!("orchestrate");
            t["requestedExecutor"] = json!("claude-code");
            t["orchestratorSession"] = json!({"id":"crash-session","resume":false});
        })
        .unwrap();
    drop(service);
    let service = sb.serve();
    let log = install_launch_stub(&sb, service.port, false);
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    std::fs::remove_file(pause).unwrap();
    // Give multiple drain ticks the unbound task. This is not a status-timer wait.
    let observed = Instant::now();
    while observed.elapsed() < Duration::from_secs(4) {
        assert_eq!(store.read(&task).unwrap().unwrap()["state"], "queued");
        assert!(launch_rows(&log).is_empty());
        std::thread::sleep(Duration::from_millis(50));
    }
    db.execute(
        "UPDATE workflow_turns SET status='starting' WHERE id='replay-turn'",
        [],
    )
    .unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(40), || db
            .query_row(
                "SELECT status='done' FROM workflow_turns WHERE id='replay-turn'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()),
        "{}; {:?}; {:?}",
        launch_logs(&sb),
        launch_rows(&log),
        store.read(&task).unwrap()
    );
    let attached: String = db
        .query_row(
            "SELECT task_id FROM workflow_turns WHERE id='replay-turn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attached, task);
    let rows = launch_rows(&log);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["session"], "crash-session");
    assert_eq!(rows[0]["credential"], "prg_");
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM tasks WHERE json_extract(record,'$.requestId')=?",
            [format!("workflow/{run}/replay-turn/turn")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    assert!(!sb.marker_present());
}

#[cfg(feature = "test-seams")]
#[test]
fn child_owned_planner_turn_uses_runner_grant_for_run_operation() {
    use std::time::Duration;
    let sb = launch_sandbox();
    let service = sb.serve();
    let log = install_launch_stub(&sb, service.port, false);
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let (root, child) = runs(&sb, &service);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute(
        "UPDATE workflow_runs SET parent_run_id=?, planner='claude-code' WHERE id=?",
        rusqlite::params![root, child],
    )
    .unwrap();
    // W5 owns turn creation; exercise the actual runner issuer and public HTTP
    // run.list with a child-owned live turn, rather than inserting a grant.
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('child-turn',?,'claude-code','starting',1,9e15)", [&child]).unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(40), || db
            .query_row(
                "SELECT status='done' FROM workflow_turns WHERE id='child-turn'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()),
        "{}; {:?}",
        launch_logs(&sb),
        launch_rows(&log)
    );
    let rows = launch_rows(&log);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["credential"], "prg_");
    assert!(rows[0]["result"].get("error").is_none(), "{rows:?}");
    assert!(
        rows[0]["result"]["result"].to_string().contains(&child),
        "{rows:?}"
    );
    let stored: String = db
        .query_row(
            "SELECT conversation_id FROM work_grants WHERE kind='run' AND task_id='child-turn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, child);
    assert!(!sb.marker_present());
}

/// A task that runs its first attempt, with a work node under `parent`.
fn running_task(sb: &Sandbox, id: &str, parent: Option<&str>) {
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id":id,"rev":1,"state":"running","kind":"debug","brief":{"repo":sb.repo(),"goal":"work"},"createdAt":1,"attempts":[],"worktree":sb.repo(),"executor":"codex"}),
            1.0,
        )
        .unwrap();
    pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute(
        "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?1,?2,?3,?4,'{\"allowDelegation\":true}','[]')",
        rusqlite::params![id, parent, parent.unwrap_or(id), i64::from(parent.is_some())],
    )
    .unwrap();
}

/// A live work grant waits for, reads the log of and diffs the task it is bound to and that task's
/// children, as TypeScript's `authorizeWorkOperation` allows. Any other task is a refusal, and a
/// dead grant answers nothing.
#[test]
fn a_work_grant_reads_the_log_and_diff_of_its_own_tree_only() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    assert_eq!(sb.http(&service, "run.list", json!({})).status, 200);
    let (own, child, other) = (
        "t-20261223-000000-aaaa",
        "t-20261223-000001-bbbb",
        "t-20261223-000002-cccc",
    );
    running_task(&sb, own, None);
    running_task(&sb, child, Some(own));
    running_task(&sb, other, None);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let mut grant = |task: &str| {
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), task, 1, now)
            .unwrap()
    };
    let (live, expired, revoked) = (grant(own), grant(own), grant(own));
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let hash = |token: &str| format!("{:x}", Sha256::digest(token.as_bytes()));
    // Issuing a grant may revoke the earlier ones of the attempt: only `live` stays live.
    db.execute("UPDATE work_grants SET revoked = 0", [])
        .unwrap();
    db.execute(
        "UPDATE work_grants SET expires = 1 WHERE hash = ?",
        [hash(&expired)],
    )
    .unwrap();
    db.execute(
        "UPDATE work_grants SET revoked = 1 WHERE hash = ?",
        [hash(&revoked)],
    )
    .unwrap();
    let params = |op: &str, id: &str| match op {
        "task.wait" => json!({"id":id,"timeout_s":1}),
        _ => json!({"id":id}),
    };
    for op in ["task.wait", "task.log", "task.diff"] {
        for id in [own, child] {
            let reply = sb.http_with_token(&service, &live, op, params(op, id));
            assert_eq!(reply.status, 200, "{op} {id}: {}", reply.body);
        }
        let reply = sb.http_with_token(&service, &live, op, params(op, other));
        assert_eq!(reply.status, 403, "{op}: {}", reply.body);
        assert!(reply.body.contains("outside the delegated subtree"));
        for (name, token) in [("expired", &expired), ("revoked", &revoked)] {
            let reply = sb.http_with_token(&service, token, op, params(op, own));
            assert_eq!(reply.status, 401, "{name} {op}: {}", reply.body);
        }
        let reply = sb.http_with_token(&service, &live, op, json!({}));
        assert_eq!(reply.status, 400, "{op} without an id: {}", reply.body);
    }
    // The same grant in the environment of a stdio session.
    let ask = |sb: &mut Sandbox, token: &str, op: &str, id: &str| {
        sb.set_env("PACER_ROLE", "executor");
        sb.set_env("PACER_TASK_ID", own);
        sb.set_env("PACER_WORK_GRANT", token);
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol":3}));
        let reply = rpc.call(op, params(op, id));
        reply["error"]["data"]["code"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    for op in ["task.wait", "task.log", "task.diff"] {
        assert_eq!(ask(&mut sb, &live, op, own), "", "{op}");
        assert_eq!(ask(&mut sb, &live, op, other), "not_allowed", "{op}");
        assert_eq!(ask(&mut sb, &expired, op, own), "not_allowed", "{op}");
        assert_eq!(ask(&mut sb, &revoked, op, own), "not_allowed", "{op}");
    }
}
