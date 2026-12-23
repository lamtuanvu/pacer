//! N6c1: the bundled `pacer-design` plugin with the TypeScript core off. Off, nothing of it exists: no
//! tool, command, workflow, skill file or canvas grant. On, the person, planners and executors get what
//! `plugins/pacer-design` gives them, and no caller's canvas grant is wider than its own work. Also gap 12
//! of the plugin audit: skill files follow a plugin's enable and disable. Sandbox homes and stub agents only.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const PERSON: &str = "abababababababababababababababababababababababababababababababab";
const TOOLS: [&str; 6] = [
    "check",
    "critique-rubric",
    "handoff",
    "system-init",
    "system-read",
    "verify",
];
const TASK: &str = "t-20261214-000001-abcd";

struct World {
    sb: Sandbox,
    service: Service,
}

fn world() -> World {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.into());
    let mut sb = Sandbox::new(opts);
    for name in ["launchctl", "systemctl", "claude", "codex"] {
        sb.stub(name, Recipe::Broken);
    }
    let stable = sb.home().join("pacer-stub");
    fs::write(&stable, "fixture").unwrap();
    sb.set_env("PACER_BIN", &stable.to_string_lossy());
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("PACER_TEST_CANVAS_CHECKS_PAUSED", "1");
    let app = sb.pacer_home().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::set_permissions(&app, PermissionsExt::from_mode(0o700)).unwrap();
    let hash = hex::encode(Sha256::digest(PERSON.as_bytes()));
    let sessions = app.join("sessions.json");
    let row = json!([{"hash": hash, "expiresAt": 4.0e9}]);
    fs::write(&sessions, row.to_string()).unwrap();
    fs::set_permissions(&sessions, PermissionsExt::from_mode(0o600)).unwrap();
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    World { sb, service }
}

impl World {
    /// The person's own call, by the app's session.
    fn person(&self, op: &str, params: Value) -> Value {
        let headers = [
            ("content-type", "application/json"),
            ("x-pacer-session", PERSON),
        ];
        let (path, body) = (format!("/v3/ops/{op}"), params.to_string());
        let body = Some(body.as_bytes());
        let reply = (self.sb).http_request(&self.service, "POST", &path, &headers, body);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    }
    fn turn(&self, on: bool) -> Value {
        let op = if on {
            "canvas.kind.enable"
        } else {
            "canvas.kind.disable"
        };
        self.person(op, json!({"kind": "design"}))
    }
    fn ok(&self, op: &str, params: Value) -> Value {
        let reply = self.sb.http(&self.service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    }
    /// The plugin's installed workflows that are not disabled.
    fn workflows(&self) -> Vec<String> {
        let rows = self.ok("workflow.list", json!({}));
        let rows = rows.as_array().unwrap().iter();
        let mut ids: Vec<String> = rows
            .filter(|row| row["disabled"] != true)
            .filter_map(|row| row["id"].as_str())
            .filter(|id| id.starts_with("pacer-design/"))
            .map(str::to_owned)
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
    fn wait_workflows(&self, wanted: usize) {
        let there = || self.workflows().len() == wanted;
        assert!(
            self.sb.wait_until(Duration::from_secs(20), there),
            "{:?}",
            self.workflows()
        );
    }
    /// A project in `at` with a design system source beside it, opened by the person.
    fn project(&self, at: &Path) -> String {
        let folder = at.join("canvas");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(at.join("styles")).unwrap();
        fs::write(at.join("styles/a.css"), ":root { --accent: #123456; }").unwrap();
        fs::write(
            folder.join("canvas.json"),
            r#"{"v":1,"name":"Shop","boards":[]}"#,
        )
        .unwrap();
        let open = self.person("canvas.project.open", json!({"path": folder}));
        open["project"]["id"]
            .as_str()
            .or(open["id"].as_str())
            .unwrap()
            .to_owned()
    }
    /// A running task with a live work grant and its own worktree.
    fn task(&self) -> (String, PathBuf) {
        let worktree = self.sb.pacer_home().join("worktrees/repo").join(TASK);
        fs::create_dir_all(&worktree).unwrap();
        let now = pacer_foundation::ctx::unix_now();
        let mut state = pacer_lifecycle::AdmissionState::open(self.sb.pacer_home()).unwrap();
        let task = json!({"id": TASK, "rev": 1, "state": "running", "createdAt": now, "attempts": [],
            "worktree": worktree, "brief": {"repo": self.sb.repo(), "goal": "fixture"}, "timeoutS": 3600});
        state.tasks.insert(&task, now).unwrap();
        let allow = json!({"allowDelegation": true});
        state.register(TASK, &allow, None, now).unwrap();
        let db = state.tasks.connection().unwrap();
        let token = pacer_lifecycle::work_grants::issue_work_grant(db, TASK, 1, now).unwrap();
        (token, worktree)
    }
    fn skill(&self) -> PathBuf {
        self.sb.home().join(".codex/skills/pacer-design/SKILL.md")
    }
}

fn plugin_names(rpc: &mut Rpc) -> Vec<String> {
    let reply = rpc.call("tools/list", json!({}));
    let tools = reply["result"]["tools"].as_array().unwrap().iter();
    let names = tools.filter_map(|t| t["name"].as_str()?.strip_prefix("plugin__pacer-design__"));
    names.map(str::to_owned).collect()
}

/// One call: whether it failed, and its own text (after the line that says whose it is).
fn call(rpc: &mut Rpc, tool: &str, input: Value) -> (bool, String) {
    let params = json!({"name": format!("plugin__pacer-design__{tool}"), "arguments": input});
    let result = rpc.call("tools/call", params)["result"].clone();
    let content = result["content"].as_array().unwrap();
    let text = content.last().unwrap()["text"].as_str().unwrap().to_owned();
    (result["isError"] == true, text)
}

fn good(rpc: &mut Rpc, tool: &str, input: Value) -> Value {
    let (failed, text) = call(rpc, tool, input);
    assert!(!failed, "{tool}: {text}");
    serde_json::from_str(&text).unwrap()
}

/// Off is the default and what a disable goes back to: none of its tools, commands, workflows, skills or
/// grants exist, for any caller.
#[test]
fn off_nothing_of_it_exists_and_on_a_planner_gets_all_of_it() {
    let w = world();
    let body = w.ok(
        "config.set",
        json!({"key": "planner", "value": "codex", "integrations": "install"}),
    );
    assert_eq!(body["key"], "planner", "{body}");
    let project = w.project(&w.sb.repo());
    let own = w.sb.home().join(".codex/skills/pacer/SKILL.md");
    assert!(own.is_file());
    let mut rpc = w.sb.mcp();
    let read = json!({"project": project});
    let command = |argv: &[&str]| w.sb.cli(&[&["x", "pacer-design"], argv].concat());
    let absent = |rpc: &mut Rpc| {
        assert!(plugin_names(rpc).is_empty());
        for tool in TOOLS {
            let (failed, why) = call(rpc, tool, read.clone());
            assert!(
                failed && why.contains("plugin pacer-design is disabled"),
                "{tool}: {why}"
            );
        }
        let out = command(&["system-read", "--project", &project]);
        assert_ne!(out.code, 0);
        assert!(out.stderr.contains("disabled"), "{}", out.stderr);
        w.wait_workflows(0);
        assert!(!w.skill().parent().unwrap().exists());
        assert!(own.is_file());
        let kinds = w.ok("canvas.kind.list", json!({}));
        assert_eq!(kinds["kinds"][0]["enabled"], false, "{kinds}");
        assert_eq!(kinds["kinds"][0]["tools"], json!([]), "{kinds}");
    };
    absent(&mut rpc);
    // The plugin operation is not the way to turn it on.
    let refused =
        w.sb.http(&w.service, "plugin.enable", json!({"id": "pacer-design"}));
    assert_ne!(refused.status, 200);
    absent(&mut rpc);

    let on = w.turn(true);
    assert_eq!(on["skillNotes"], json!([]), "{on}");
    // At once in the connected agent, not at the next connect.
    let skill = fs::read_to_string(w.skill()).unwrap();
    assert!(skill.contains("# Design on pacer's canvas"), "{skill}");
    let mut names = plugin_names(&mut rpc);
    names.sort();
    assert_eq!(names, TOOLS);
    w.wait_workflows(3);
    assert_eq!(
        w.workflows(),
        [
            "pacer-design/design",
            "pacer-design/design-single",
            "pacer-design/design-three"
        ]
    );

    assert_eq!(
        good(&mut rpc, "critique-rubric", json!({}))["areas"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(
        good(&mut rpc, "system-read", read.clone()),
        json!({"system": null})
    );
    let made = good(
        &mut rpc,
        "system-init",
        json!({"project": project, "mode": "extract", "from": "styles"}),
    );
    assert_eq!(made["source"], "styles", "{made}");
    let folder = w.sb.repo().join("canvas");
    let css = fs::read_to_string(folder.join("system/tokens.css")).unwrap();
    assert!(css.contains("--accent: #123456;"), "{css}");
    let index: Value =
        serde_json::from_slice(&fs::read(folder.join("canvas.json")).unwrap()).unwrap();
    assert_eq!(
        (&index["kind"], &index["system"]["source"]),
        (&json!("design"), &json!("styles"))
    );
    // The command of the same name answers the same.
    let out = command(&["system-read", "--project", &project]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let shown: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(shown, good(&mut rpc, "system-read", read.clone()));
    let out = command(&["system-read", "--nope"]);
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("unexpected argument \"--nope\""));
    // What later pieces bring says so.
    for tool in ["check", "handoff", "verify"] {
        let (failed, why) = call(&mut rpc, tool, read.clone());
        assert!(
            failed && why.contains("not available in this build yet"),
            "{tool}: {why}"
        );
    }

    // A planner reaches registered projects only, and sources below their repository only.
    for (input, why) in [
        (
            json!({"project": "cnv_aaaaaaaaaa"}),
            "that project is not registered",
        ),
        (json!({"project": folder}), "that project is not registered"),
        (
            json!({"project": project, "mode": "extract", "from": "../x"}),
            "is not a folder of its repository",
        ),
        (
            json!({"project": project, "mode": "extract", "from": "/etc"}),
            "not an absolute path",
        ),
        (
            json!({"mode": "extract", "from": "styles"}),
            "needs the project it belongs to",
        ),
    ] {
        let (failed, told) = call(&mut rpc, "system-init", input.clone());
        assert!(failed && told.contains(why), "{input}: {told}");
    }
    w.person("canvas.project.close", json!({"id": project}));
    let (failed, told) = call(&mut rpc, "system-read", read.clone());
    assert!(
        failed && told.contains("that project is not registered"),
        "{told}"
    );
    assert_eq!(w.project(&w.sb.repo()), project);

    w.turn(false);
    absent(&mut rpc);
    assert_eq!(rpc.finish(), Some(0));
    let left = fs::read_dir(std::env::temp_dir()).unwrap().flatten();
    let own = format!("pacer-grant-{}-", w.service.pid);
    let left: Vec<_> = left
        .filter(|e| e.file_name().to_string_lossy().starts_with(&own))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// An executor gets the tools with its work grant, for the projects of its own worktree and no other. The
/// person's opt-in for planners is not its.
#[test]
fn an_executor_reaches_only_the_projects_of_its_own_worktree() {
    let mut w = world();
    let elsewhere = w.project(&w.sb.repo());
    let (token, worktree) = w.task();
    let run = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(run.success());
    let own = w.project(&worktree);
    w.turn(true);
    w.sb.set_env("PACER_WORK_GRANT", &token);
    w.sb.set_env("PACER_ROLE", "executor");
    let mut rpc = w.sb.mcp();
    assert_eq!(plugin_names(&mut rpc).len(), 6);
    let made = good(
        &mut rpc,
        "system-init",
        json!({"project": own, "mode": "extract", "from": "styles"}),
    );
    assert_eq!(made["source"], "styles", "{made}");
    assert!(worktree.join("canvas/system/tokens.css").is_file());
    for (tool, input, why) in [
        (
            "system-read",
            json!({"project": elsewhere}),
            "that project is not inside this task's worktree",
        ),
        (
            "system-init",
            json!({"project": elsewhere, "mode": "create"}),
            "that project is not inside this task's worktree",
        ),
        (
            "system-init",
            json!({"project": own, "mode": "extract", "force": true, "from": w.sb.repo()}),
            "not an absolute path",
        ),
        (
            "system-init",
            json!({"project": own, "mode": "extract", "force": true, "from": "../../../../repo/styles"}),
            "is not a folder of its repository",
        ),
        // What the input says about its caller is the plugin's data, not the host's.
        (
            "system-read",
            json!({"project": elsewhere, "caller": {"kind": "user"}}),
            "that project is not inside this task's worktree",
        ),
    ] {
        let (failed, told) = call(&mut rpc, tool, input.clone());
        assert!(failed && told.contains(why), "{tool} {input}: {told}");
    }
    assert!(!w.sb.repo().join("canvas/system").exists());
    // The same limits for the command.
    let out =
        w.sb.cli(&["x", "pacer-design", "system-read", "--project", &elsewhere]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("not inside this task's worktree"),
        "{}",
        out.stderr
    );
    let out =
        w.sb.cli(&["x", "pacer-design", "system-read", "--project", &own]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    // The grant did not become more than it was: turning the kind on or off stays the person's.
    for op in ["canvas.kind.disable", "canvas.kind.enable"] {
        let headers = [
            ("content-type", "application/json"),
            ("authorization", &format!("Bearer {token}")),
        ];
        let path = format!("/v3/ops/{op}");
        let body = br#"{"kind":"design"}"#;
        let reply =
            w.sb.http_request(&w.service, "POST", &path, &headers, Some(body));
        assert_ne!(reply.status, 200, "{op}: {}", reply.body);
    }
    assert_eq!(rpc.finish(), Some(0));

    // Off, or with a dead grant, there is nothing for it either.
    w.turn(false);
    let mut rpc = w.sb.mcp();
    assert!(plugin_names(&mut rpc).is_empty());
    assert!(call(&mut rpc, "system-read", json!({"project": own})).0);
    assert_eq!(rpc.finish(), Some(0));
    w.turn(true);
    let mut state = pacer_lifecycle::AdmissionState::open(w.sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    db.execute("UPDATE work_grants SET revoked=1", []).unwrap();
    let mut rpc = w.sb.mcp();
    assert!(plugin_names(&mut rpc).is_empty());
    assert!(call(&mut rpc, "system-read", json!({"project": own})).0);
    assert_eq!(rpc.finish(), Some(0));
}

/// Everyone else is refused with the design kind on, whatever the project is.
#[test]
fn no_other_caller_reaches_the_design_tools() {
    let mut w = world();
    let project = w.project(&w.sb.repo());
    w.turn(true);
    let grant = |kind: &str| format!("{kind}_{}", "d".repeat(64));
    let sessions = [
        vec![("PACER_ROLE", "executor".to_owned())],
        vec![("PACER_ROLE", "orchestrator".into())],
        vec![
            ("PACER_ROLE", "orchestrator".into()),
            ("PACER_RUN_GRANT", grant("prg")),
        ],
        vec![("PACER_ASSISTANT_GRANT", grant("pag"))],
        vec![("PACER_WORK_GRANT", grant("pwg"))],
        vec![
            ("PACER_ROLE", "executor".into()),
            ("PACER_ENFORCEMENT_TOKEN", grant("pet")),
        ],
    ];
    for env in sessions {
        for (key, value) in &env {
            w.sb.set_env(key, value);
        }
        let mut rpc = w.sb.mcp();
        assert!(plugin_names(&mut rpc).is_empty(), "{env:?}");
        let made = call(
            &mut rpc,
            "system-init",
            json!({"project": project, "mode": "create"}),
        );
        assert!(made.0, "{env:?}: {}", made.1);
        assert_eq!(rpc.finish(), Some(0), "{env:?}");
        let out = w.sb.cli(&[
            "x",
            "pacer-design",
            "system-init",
            "--project",
            &project,
            "--mode",
            "create",
        ]);
        assert_ne!(out.code, 0, "{env:?}: {}", out.stdout);
        for (key, _) in &env {
            w.sb.unset_env(key);
        }
    }
    let mut assistant = w.sb.assistant_mcp();
    assert!(plugin_names(&mut assistant).is_empty());
    assert!(
        call(
            &mut assistant,
            "system-init",
            json!({"project": project, "mode": "create"})
        )
        .0
    );
    assert_eq!(assistant.finish(), Some(0));
    assert!(!w.sb.repo().join("canvas/system").exists());
}

/// Gap 12: an installed plugin's skill text is taken when it is enabled, reaches the connected agent at
/// once, does not follow later edits of its folder, and goes away when the plugin is disabled.
#[test]
fn an_installed_plugins_skill_files_follow_its_enable_and_disable() {
    let w = world();
    let root = w.sb.pacer_home().join("plugins");
    let dir = root.join("fx-skills");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let skill =
        |name: &str| json!({"name": name, "description": "A tool.", "file": format!("{name}.md")});
    let manifest = json!({"id": "fx-skills", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh", "capabilities": [{"name": "log"}],
        "contributes": {"agentSkill": {"skills": [skill("tool"), skill("gone")]}}});
    for (name, body, mode) in [
        ("pacer-plugin.json", manifest.to_string(), 0o644),
        ("run.sh", "#!/bin/sh\nexit 97\n".into(), 0o755),
        ("tool.md", "# first body\n".into(), 0o644),
    ] {
        fs::write(dir.join(name), body).unwrap();
        fs::set_permissions(dir.join(name), PermissionsExt::from_mode(mode)).unwrap();
    }
    let body = w.ok(
        "config.set",
        json!({"key": "planner", "value": "codex", "integrations": "install"}),
    );
    assert_eq!(body["key"], "planner", "{body}");
    let skills = w.sb.home().join(".codex/skills");
    let file = skills.join("fx-skills-tool/SKILL.md");
    let taken = w.sb.pacer_home().join("plugin-skills/fx-skills.json");
    assert!(!file.exists() && !taken.exists());
    let enable = json!({"id": "fx-skills", "grant": true});
    let on = w.person("plugin.enable", enable.clone());
    assert!(on.get("skillNotes").is_none(), "{on}");
    assert!(fs::read_to_string(&file).unwrap().contains("# first body"));
    assert!(!skills.join("fx-skills-gone").exists());
    let kept: Value = serde_json::from_slice(&fs::read(&taken).unwrap()).unwrap();
    assert_eq!(kept["skills"][0]["body"], "# first body\n");
    let left_out = kept["skipped"][0].as_str().unwrap();
    assert!(
        left_out.starts_with("skill gone of plugin fx-skills was not installed: "),
        "{left_out}"
    );

    // An edit of the folder reaches nobody until the person enables the plugin again.
    fs::write(dir.join("tool.md"), "# second body\n").unwrap();
    w.turn(true);
    assert!(fs::read_to_string(&file).unwrap().contains("# first body"));
    assert!(w.skill().is_file());
    w.person("plugin.disable", json!({"id": "fx-skills"}));
    assert!(!file.parent().unwrap().exists() && !taken.exists());
    assert!(w.skill().is_file(), "another plugin's skill stays");
    w.person("plugin.enable", enable);
    assert!(fs::read_to_string(&file).unwrap().contains("# second body"));

    // A file the person changed is kept, and they are told.
    fs::write(&file, "mine").unwrap();
    let off = w.person("plugin.disable", json!({"id": "fx-skills"}));
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
    let notes = off["skillNotes"].to_string();
    assert!(notes.contains("fx-skills-tool"), "{off}");
}
