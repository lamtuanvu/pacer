//! S4.9 scenarios: `doctor.run` and `pacer doctor`, black-box with the core off. Every
//! launchd and systemd touch goes to the recording service manager (`test-seams`), with
//! recording `launchctl` and `systemctl` stubs first on the sandbox PATH; each scenario ends
//! by checking that neither ran. HOME and PACER_HOME are the sandbox's own.
#![allow(clippy::unwrap_used)]
#![cfg_attr(not(feature = "test-seams"), allow(dead_code, unused_imports))]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// A codex planner with one claude executor: no Claude hooks to configure.
const STRATEGY: &str = "planner: codex\naccounts:\n  codex: {kind: codex}\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

struct World {
    sb: Sandbox,
    root: PathBuf,
    tool_log: PathBuf,
    agent_log: PathBuf,
}

fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn world(test: &str, strategy: Option<&str>) -> World {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: strategy.map(str::to_owned),
        ..Opts::core_off()
    });
    let base = sb.home().parent().unwrap().to_path_buf();
    let label = if cfg!(target_os = "macos") {
        format!("com.pacer.test.s49{test}{}", std::process::id())
    } else {
        format!("pacer-test-s49{test}{}", std::process::id())
    };
    let stable = base.join("stable/pacer");
    script(&stable, "#!/bin/sh\nexit 0\n");
    let tool_log = base.join("manager-tool.log");
    let recorder = |tool: &str| {
        format!(
            "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 1\n",
            tool_log.display()
        )
    };
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(tool, &recorder(tool));
        let path = base.join("tools").join(tool);
        script(&path, &recorder(tool));
        sb.set_env(
            if tool == "launchctl" {
                "PACER_TEST_LAUNCHCTL"
            } else {
                "PACER_TEST_SYSTEMCTL"
            },
            &path.display().to_string(),
        );
    }
    // The agent CLIs the strategy names, as stubs that record any run: a doctor only looks
    // for them on PATH, so the log must stay empty.
    let agent_log = base.join("agent-calls.log");
    for agent in ["codex", "claude"] {
        sb.stub_script(
            agent,
            &format!(
                "#!/bin/sh\necho \"{agent} $*\" >> '{}'\nexit 0\n",
                agent_log.display()
            ),
        );
    }
    let root = base.join("svc");
    sb.set_env("PACER_TEST_SERVICE_LABEL", &label);
    sb.set_env("PACER_TEST_SERVICE_ROOT", &root.display().to_string());
    sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "800");
    sb.set_env("PACER_TEST_RELOAD_TIMING_MS", "50,50,50");
    sb.set_env("PACER_BIN", &stable.display().to_string());
    World {
        sb,
        root,
        tool_log,
        agent_log,
    }
}

impl World {
    /// The link check reads `/v3/snapshot`, which a core-off serve answers after trying the
    /// core for its parts: the harness records that attempt, so each serve scenario names it.
    fn expect_snapshot_reach(&mut self) {
        self.sb.allow_core_reach("snapshot (core parts)");
    }

    /// A running serve that the recording manager reports as the job, the service installed.
    fn installed_service(&mut self) -> Service {
        self.expect_snapshot_reach();
        let service = self.sb.serve();
        fs::create_dir_all(&self.root).unwrap();
        fs::write(self.root.join("pid"), service.pid.to_string()).unwrap();
        self.sb.set_env("PACER_PORT", &service.port.to_string());
        let out = self.sb.cli(&["service", "install"]);
        assert_eq!(out.code, 0, "{out:?}");
        service
    }

    fn doctor(&self, service: &Service) -> Value {
        let reply = self.sb.http(service, "doctor.run", json!({}));
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.json()["result"].clone()
    }

    fn assert_no_tool_ran(&self) {
        let log = fs::read_to_string(&self.tool_log).unwrap_or_default();
        assert!(log.is_empty(), "a service manager tool ran: {log}");
        let agents = fs::read_to_string(&self.agent_log).unwrap_or_default();
        assert!(agents.is_empty(), "an agent CLI ran: {agents}");
    }
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no check {name}: {}", report["checks"]))
}

fn names(report: &Value) -> Vec<&str> {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect()
}

/// Everything a doctor run must leave alone: all of HOME and all of PACER_HOME except the
/// report. Files the running service itself rewrites (its runtime lease and health, logs, the
/// worker's heartbeat) are compared by presence only.
fn guarded(world: &World) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let pacer_home = world.sb.pacer_home();
    let mut stack = vec![world.sb.home(), pacer_home.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let key = path.display().to_string();
            if path == pacer_home.join("diagnostics/doctor-latest.json") {
                continue;
            }
            let rel = path
                .strip_prefix(&pacer_home)
                .ok()
                .map(|r| r.display().to_string());
            let volatile = rel.as_deref().is_some_and(|r| {
                r.starts_with("run/")
                    || r.starts_with("logs/")
                    || r.starts_with("state/background-worker")
                    // Native workflow/runtime loops own SQLite coordination pages even
                    // while doctor reads. Keep checking their presence, and keep the
                    // primary database and all user configuration byte-for-byte.
                    || matches!(r, "state/tasks.db-wal" | "state/tasks.db-shm")
                    || r.starts_with("status")
                    || r.starts_with("cache/")
                    || r.starts_with("events")
            });
            out.insert(
                key,
                if volatile {
                    vec![]
                } else {
                    fs::read(&path).unwrap_or_default()
                },
            );
        }
    }
    // WAL bytes include transaction framing and shared-memory coordination. Compare
    // committed rows too, so excluding those files cannot hide a doctor DB mutation.
    let db_path = pacer_home.join("state/tasks.db");
    if db_path.is_file() {
        let db = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut schema = db
            .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap();
        let tables = schema
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .unwrap();
        let mut snapshot = Vec::new();
        for table in tables {
            let (name, sql) = table.unwrap();
            snapshot.push(format!("{name}: {sql:?}"));
            let mut statement = db
                .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))
                .unwrap();
            let columns = statement.column_count();
            let mut rows = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|i| row.get::<_, rusqlite::types::Value>(i))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .map(|row| format!("{:?}", row.unwrap()))
                .collect::<Vec<_>>();
            rows.sort();
            snapshot.extend(rows);
        }
        out.insert(
            "committed SQLite schema and rows".into(),
            snapshot.join("\n").into_bytes(),
        );
    }
    out
}

#[cfg(feature = "test-seams")]
mod with_the_recording_service_manager {
    use super::*;

    #[test]
    fn s4_9_a_healthy_sandbox_is_ok_with_no_warnings_and_the_report_is_stored() {
        let mut w = world("a", Some(STRATEGY));
        let service = w.installed_service();
        let report = w.doctor(&service);
        let bad: Vec<&Value> = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| matches!(c["level"].as_str(), Some("warn" | "fail")))
            // A slow loopback read is host load, not a fault of the install.
            .filter(|c| {
                !(c["name"] == "Link latency"
                    && c["detail"].as_str().unwrap().contains("target < 50 ms"))
            })
            .collect();
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(check(&report, "Service")["level"], "ok");
        assert_eq!(check(&report, "Strategy")["detail"], "default");
        assert_eq!(check(&report, "Installs")["level"], "info");
        assert_eq!(check(&report, "Installation owner")["level"], "info");
        assert_eq!(report["planner"], "codex");
        let stored: Value = serde_json::from_slice(
            &fs::read(w.sb.pacer_home().join("diagnostics/doctor-latest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored, report);
        let mode = fs::metadata(w.sb.pacer_home().join("diagnostics/doctor-latest.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_9_each_defect_is_its_own_finding_with_its_level_and_remedy() {
        // A Claude planner: hooks apply. The service is never registered, the codex CLI is
        // gone, the Claude settings carry no hooks, and the pacer skill was edited.
        let yaml = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n";
        let mut w = world("b", Some(yaml));
        w.expect_snapshot_reach();
        let service = w.sb.serve();
        fs::create_dir_all(&w.root).unwrap();
        fs::write(w.root.join("pid"), service.pid.to_string()).unwrap();
        // `codex` is not a stub in this sandbox: remove the one the world made.
        fs::remove_file(w.sb.stubs_dir().join("codex")).unwrap();
        let home = w.sb.home();
        fs::create_dir_all(home.join(".claude/skills/pacer")).unwrap();
        fs::write(home.join(".claude/settings.json"), r#"{"hooks":{}}"#).unwrap();
        fs::write(
            home.join(".claude/skills/pacer/SKILL.md"),
            "edited by the person\n",
        )
        .unwrap();
        let recorded = format!("{}\n", "original");
        let manifest = json!({"version": 1, "planners": {"claude-code": {
            "planner": "claude-code", "installedAt": 1, "pacerArgv": ["pacer"], "commands": [], "notes": [],
            "files": [{"path": home.join(".claude/skills/pacer/SKILL.md").display().to_string(),
                "action": "created", "undo": [],
                "afterHash": hex_sha(recorded.as_bytes())}]}}});
        fs::write(
            w.sb.pacer_home().join("install-manifest.json"),
            manifest.to_string(),
        )
        .unwrap();
        let report = w.doctor(&service);
        let service_check = check(&report, "Service");
        assert_eq!(service_check["level"], "warn");
        assert_eq!(service_check["fix"], "pacer service install");
        assert_eq!(service_check["remedy"]["op"], "service.install");
        let binary = check(&report, "Binary codex");
        assert_eq!(binary["level"], "fail");
        assert_eq!(binary["remedy"]["kind"], "agent");
        let hooks = check(&report, "Claude hook configuration");
        assert_eq!(hooks["level"], "warn");
        assert_eq!(hooks["remedy"]["op"], "agent.preview");
        let skill = check(&report, "Skill claude-code");
        assert_eq!(
            (skill["level"].as_str(), skill["remedy"]["kind"].as_str()),
            (Some("warn"), Some("review"))
        );
        assert_eq!(check(&report, "Install claude-code")["level"], "warn");
        // One finding per defect, each its own entry.
        let list = names(&report);
        for name in [
            "Service",
            "Binary codex",
            "Claude hook configuration",
            "Skill claude-code",
        ] {
            assert_eq!(
                list.iter().filter(|n| **n == name).count(),
                1,
                "{name}: {list:?}"
            );
        }
        w.assert_no_tool_ran();
    }

    fn hex_sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn s4_9_a_check_that_hangs_ends_at_the_bound_and_is_unverified() {
        let mut w = world("c", Some(STRATEGY));
        w.sb.set_env("PACER_TEST_DOCTOR_HANG_MS", "300");
        let service = w.installed_service();
        let started = std::time::Instant::now();
        let report = w.doctor(&service);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        let hung = check(&report, "Seam hang");
        assert_eq!(hung["level"], "warn");
        assert_eq!(hung["evidence"], "unverified");
        assert!(hung["detail"].as_str().unwrap().contains("did not finish"));
        assert_eq!(hung["remedy"]["kind"], "internal");
        // The other checks still reported.
        assert_eq!(check(&report, "Service")["level"], "ok");
        w.assert_no_tool_ran();
    }

    #[test]
    fn s4_9_running_it_twice_changes_no_file_but_the_report() {
        let mut w = world("d", Some(STRATEGY));
        let service = w.installed_service();
        // Warm the lazily initialized workflow store before measuring doctor.
        // Background start-up and bundled-definition loading are service writes.
        for op in ["run.list", "workflow.list"] {
            let reply = w.sb.http(&service, op, json!({}));
            assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        }
        // An expired snapshot and a lock file doctor must neither prune nor create over.
        let old = w.sb.pacer_home().join("undo/claude-code");
        fs::create_dir_all(&old).unwrap();
        fs::write(
            old.join("meta.json"),
            r#"{"at":1,"revision":"r","size":0,"files":[]}"#,
        )
        .unwrap();
        fs::create_dir_all(w.sb.pacer_home().join("install-locks")).unwrap();
        w.doctor(&service);
        let before = guarded(&w);
        w.doctor(&service);
        assert!(old.join("meta.json").exists(), "doctor must not prune");
        let after = guarded(&w);
        let changed: Vec<_> = after
            .iter()
            .filter(|(k, v)| before.get(*k) != Some(v))
            .map(|(k, _)| k)
            .chain(before.keys().filter(|k| !after.contains_key(*k)))
            .collect();
        assert!(changed.is_empty(), "doctor changed files: {changed:?}");
        w.assert_no_tool_ran();
    }
}

#[test]
fn s4_9_an_executor_session_does_not_read_the_agent_folders() {
    let mut w = world(
        "e",
        Some(
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n",
        ),
    );
    let home = w.sb.home();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/settings.json"), r#"{"hooks":{}}"#).unwrap();
    let normal = w.sb.cli(&["doctor", "--json"]);
    let report: Value =
        serde_json::from_str(&normal.stdout).unwrap_or_else(|e| panic!("{e}: {normal:?}"));
    assert!(
        report
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "Claude hook configuration" && c["level"] == "warn")
    );
    w.sb.set_env("PACER_ROLE", "executor");
    let skipped = w.sb.cli(&["doctor", "--json"]);
    let report: Value =
        serde_json::from_str(&skipped.stdout).unwrap_or_else(|e| panic!("{e}: {skipped:?}"));
    let hooks = report
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Claude hook configuration")
        .unwrap();
    assert_eq!(hooks["level"], "info");
    assert!(
        hooks["detail"]
            .as_str()
            .unwrap()
            .contains("executor session")
    );
    w.assert_no_tool_ran();
}

#[test]
fn s4_9_the_cli_prints_findings_and_exits_one_on_a_failure() {
    let w = world("f", None);
    let out = w.sb.cli(&["doctor"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stdout.contains("[FAIL] Strategy:"), "{}", out.stdout);
    assert!(out.stdout.contains("  fix: pacer init"), "{}", out.stdout);
    let usage = w.sb.cli(&["doctor", "--bogus"]);
    assert_eq!(usage.code, 2);
    assert!(usage.stderr.contains("usage: pacer doctor [--json]"));
    w.assert_no_tool_ran();
}
