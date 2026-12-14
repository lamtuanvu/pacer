#![allow(clippy::unwrap_used)]
use crate::{
    env::{DoctorEnv, Probes, Ran, ServiceFacts, ServiceProbe},
    model::{Check, Kind, Level, remedy_command, render, with_remedies},
    ops,
    registry::{DEFAULT_BOUND, DoctorCheck, Registry},
    store,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n";

struct Fake {
    binaries: HashSet<String>,
    ran: Mutex<Vec<Vec<String>>>,
    reply: Mutex<Ran>,
}

impl Fake {
    fn new(binaries: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            binaries: binaries.iter().map(|b| (*b).to_owned()).collect(),
            ran: Mutex::default(),
            reply: Mutex::new(Ran {
                code: Some(0),
                ..Ran::default()
            }),
        })
    }
}

impl Probes for Fake {
    fn which(&self, name: &str) -> Option<PathBuf> {
        self.binaries
            .contains(name)
            .then(|| PathBuf::from(format!("/fake/bin/{name}")))
    }

    fn run(&self, argv: &[String], _: Duration) -> std::io::Result<Ran> {
        self.ran.lock().unwrap().push(argv.to_vec());
        Ok(self.reply.lock().unwrap().clone())
    }
}

struct FakeService(Result<ServiceFacts, String>);

impl ServiceProbe for FakeService {
    fn status(&self) -> Result<ServiceFacts, String> {
        self.0.clone()
    }
}

struct World {
    _dir: tempfile::TempDir,
    home: PathBuf,
    pacer: PathBuf,
    probes: Arc<Fake>,
    service: Result<ServiceFacts, String>,
    env: HashMap<String, String>,
}

fn healthy() -> ServiceFacts {
    ServiceFacts {
        installed: true,
        running: true,
        healthy: true,
        binary_matches: true,
    }
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (home, pacer) = (base.join("home"), base.join("home/.pacer"));
    fs::create_dir_all(&pacer).unwrap();
    fs::write(pacer.join("strategy.yaml"), STRATEGY).unwrap();
    World {
        _dir: dir,
        home,
        pacer,
        probes: Fake::new(&["claude", "codex", "pacer"]),
        service: Ok(healthy()),
        env: HashMap::new(),
    }
}

impl World {
    fn env(&self) -> Arc<DoctorEnv> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.pacer.clone(),
            self.env.clone(),
            1000.0,
        );
        Arc::new(DoctorEnv {
            ctx,
            exe: PathBuf::from("/fake/bin/pacer"),
            probes: self.probes.clone(),
            service: Arc::new(FakeService(self.service.clone())),
        })
    }

    fn run(&self) -> Vec<Check> {
        let env = self.env();
        ops::run_checks(&crate::checks::standard(), env)
    }

    fn find(&self, name: &str) -> Check {
        let checks = self.run();
        checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "no check {name}: {:?}",
                    checks.iter().map(|c| &c.name).collect::<Vec<_>>()
                )
            })
            .clone()
    }

    /// An install record for `target` with one recorded file.
    fn record(&self, target: &str, planner: &str, files: Value) {
        let doc = json!({"version": 1, "planners": {target: {
            "planner": planner, "installedAt": 1, "pacerArgv": ["pacer"], "files": files,
            "commands": [], "notes": []}}});
        fs::write(self.pacer.join("install-manifest.json"), doc.to_string()).unwrap();
    }
}

fn sha(text: &str) -> String {
    pacer_agent_connect::fsx::sha256_hex(text.as_bytes())
}

fn tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.insert(
                    rel,
                    sha(&String::from_utf8_lossy(&fs::read(&path).unwrap())),
                );
            }
        }
    }
    out
}

#[test]
fn every_warning_and_failure_gets_one_remedy_and_nothing_else_does() {
    let checks = with_remedies(vec![
        Check::ok("a", "fine"),
        Check::info("b", "note"),
        Check::warn("c", "bad"),
        Check::new("d", Level::Fail, "worse")
            .remedy(crate::model::remedies::service("Install service")),
    ]);
    assert!(checks[0].remedy.is_none() && checks[1].remedy.is_none());
    assert_eq!(checks[2].remedy.as_ref().unwrap().kind, Kind::Agent);
    assert_eq!(checks[3].remedy.as_ref().unwrap().label, "Install service");
    let command = remedy_command(checks[3].remedy.as_ref().unwrap());
    assert_eq!(command.as_deref(), Some("pacer service install"));
    assert!(render(&checks).contains("[warn] c: bad\n  run: pacer api call doctor.fix.delegate"));
}

struct Slow(Duration);

impl DoctorCheck for Slow {
    fn id(&self) -> &'static str {
        "Slow"
    }
    fn bound(&self) -> Duration {
        Duration::from_millis(150)
    }
    fn run(&self, _: &DoctorEnv) -> Vec<Check> {
        std::thread::sleep(self.0);
        vec![Check::ok("Slow", "done")]
    }
}

struct Boom;

impl DoctorCheck for Boom {
    fn id(&self) -> &'static str {
        "Boom"
    }
    fn run(&self, _: &DoctorEnv) -> Vec<Check> {
        panic!("a check failed");
    }
}

struct Folders;

impl DoctorCheck for Folders {
    fn id(&self) -> &'static str {
        "Folders"
    }
    fn reads_agent_folders(&self) -> bool {
        true
    }
    fn run(&self, _: &DoctorEnv) -> Vec<Check> {
        vec![Check::ok("Folders", "read")]
    }
}

#[test]
fn a_hung_check_is_unverified_at_the_bound_and_the_rest_still_report() {
    let w = world();
    let mut registry = Registry::new();
    registry
        .register(Slow(Duration::from_secs(20)))
        .register(Boom);
    registry.register(Slow(Duration::ZERO));
    let started = std::time::Instant::now();
    let found = registry.run(&w.env(), false);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(found.len(), 3);
    assert_eq!(found[0].level, Level::Warn);
    assert_eq!(found[0].evidence, Some(crate::Evidence::Unverified));
    assert!(found[0].detail.contains("did not finish"));
    assert_eq!(found[0].remedy.as_ref().unwrap().kind, Kind::Internal);
    assert!(found[1].detail.contains("stopped before it could report"));
    assert_eq!(found[2].level, Level::Ok);
    assert_eq!(DEFAULT_BOUND, Duration::from_secs(10));
}

#[test]
fn an_executor_session_skips_the_checks_that_read_agent_folders() {
    let mut w = world();
    let mut registry = Registry::new();
    registry.register(Folders);
    w.env.insert("PACER_ROLE".into(), "executor".into());
    let found = ops::run_checks(&registry, w.env());
    assert_eq!(found[0].level, Level::Info);
    assert!(found[0].detail.contains("Skipped in an executor session"));
    w.env.clear();
    assert_eq!(ops::run_checks(&registry, w.env())[0].detail, "read");
}

#[test]
fn a_service_that_is_not_registered_is_one_finding_with_the_install_remedy() {
    let mut w = world();
    w.service = Ok(ServiceFacts {
        installed: false,
        ..healthy()
    });
    let check = w.find("Service");
    assert_eq!(check.level, Level::Warn);
    assert_eq!(check.fix.as_deref(), Some("pacer service install"));
    assert_eq!(check.remedy.unwrap().label, "Install service");
    w.service = Ok(ServiceFacts {
        healthy: false,
        ..healthy()
    });
    let check = w.find("Service");
    assert_eq!(check.fix.as_deref(), Some("pacer service restart"));
    w.service = Err("Refusing development service command".into());
    assert_eq!(w.find("Service").level, Level::Info);
    w.service = Ok(healthy());
    assert_eq!(w.find("Service").level, Level::Ok);
}

#[test]
fn a_missing_agent_binary_is_a_failure_naming_the_fix() {
    let mut w = world();
    w.probes = Fake::new(&["claude", "pacer"]);
    let checks = w.run();
    let binary = checks.iter().find(|c| c.level == Level::Fail).unwrap();
    assert_eq!(binary.name, "Binary codex");
    assert_eq!(binary.detail, "codex missing");
    assert_eq!(
        binary.fix.as_deref(),
        Some("install codex or remove providers.codex")
    );
    assert!(
        checks
            .iter()
            .any(|c| c.name == "Binary claude-code" && c.level == Level::Ok),
        "{checks:?}"
    );
}

#[test]
fn a_modified_pacer_skill_and_a_stale_record_are_separate_findings() {
    let w = world();
    let skill = w.home.join(".claude/skills/pacer/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "edited by the person\n").unwrap();
    let policy = w.home.join(".claude/rules/pacer.md");
    fs::create_dir_all(policy.parent().unwrap()).unwrap();
    fs::write(&policy, "policy\n").unwrap();
    w.record(
        "claude-code",
        "claude-code",
        json!([
            {"path": skill.display().to_string(), "action": "created", "afterHash": sha("original\n"), "undo": []},
            {"path": policy.display().to_string(), "action": "created", "afterHash": sha("policy\n"), "undo": []},
        ]),
    );
    let checks = w.run();
    let skill_check = checks
        .iter()
        .find(|c| c.name == "Skill claude-code")
        .unwrap();
    assert_eq!(skill_check.level, Level::Warn);
    assert_eq!(
        skill_check.fix.as_deref(),
        Some("pacer install claude-code")
    );
    let remedy = skill_check.remedy.as_ref().unwrap();
    assert_eq!(
        (remedy.kind, remedy.op.as_deref()),
        (Kind::Review, Some("agent.preview"))
    );
    let install = checks
        .iter()
        .find(|c| c.name == "Install claude-code")
        .unwrap();
    assert_eq!(install.level, Level::Warn);
    assert!(install.detail.contains("SKILL.md") && !install.detail.contains("pacer.md"));
}

#[test]
fn an_intact_install_and_a_service_record_report_ok_and_the_service_remedy() {
    let w = world();
    let policy = w.home.join("svc.plist");
    fs::write(&policy, "plist\n").unwrap();
    w.record(
        "service",
        "service",
        json!([{"path": policy.display().to_string(), "action": "created", "afterHash": sha("plist\n"), "undo": []}]),
    );
    assert_eq!(w.find("Install service").level, Level::Ok);
    fs::remove_file(&policy).unwrap();
    let check = w.find("Install service");
    assert_eq!(check.level, Level::Warn);
    assert_eq!(check.remedy.unwrap().label, "Install service");
}

#[test]
fn a_stale_hook_file_is_one_finding_and_a_configured_one_passes() {
    let w = world();
    let settings = w.home.join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, r#"{"hooks": {}}"#).unwrap();
    let check = w.find("Claude hook configuration");
    assert_eq!(check.level, Level::Warn);
    assert!(
        check
            .detail
            .starts_with("Missing or unsupported session-start")
    );
    assert_eq!(
        check.remedy.as_ref().unwrap().params.as_ref().unwrap()["agent"],
        "claude-code"
    );
    let hook = |event: &str, matcher: Option<&str>, command: &str| {
        let mut group = json!({"hooks": [{"type": "command", "command": command}]});
        if let Some(m) = matcher {
            group["matcher"] = m.into();
        }
        json!({event: [group]})
    };
    let mut hooks = serde_json::Map::new();
    for h in [
        hook("SessionStart", None, "pacer status --hook claude-code"),
        hook(
            "PreToolUse",
            Some("Agent|Task|Bash"),
            "pacer guard --planner claude-code",
        ),
        hook("Stop", None, "pacer msg hook stop --planner claude-code"),
        hook(
            "UserPromptSubmit",
            None,
            "pacer msg hook prompt --planner claude-code",
        ),
    ] {
        hooks.extend(h.as_object().unwrap().clone());
    }
    fs::write(&settings, json!({"hooks": hooks}).to_string()).unwrap();
    assert_eq!(w.find("Claude hook configuration").level, Level::Ok);
    assert_eq!(w.find("Claude message hooks").level, Level::Ok);
    assert_eq!(
        w.find("Claude host invocation").evidence,
        Some(crate::Evidence::Unverified)
    );
}

#[test]
fn notification_findings_follow_the_registered_desktop() {
    let w = world();
    let state = w.pacer.join("state");
    fs::create_dir_all(&state).unwrap();
    assert_eq!(
        w.find("Notifications").detail,
        "The pacer app isn't open; banners come from the system fallback"
    );
    let client = |extra: Value| {
        let mut row = json!({"client_id": "c", "kind": "desktop", "version": "1", "notifier": true, "registeredAt": 900, "heartbeatAt": 990});
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        fs::write(state.join("clients.json"), json!([row]).to_string()).unwrap();
    };
    client(json!({"notification_permission": "denied"}));
    let denied = w.find("Notifications");
    assert_eq!(denied.level, Level::Warn);
    assert_eq!(denied.remedy.unwrap().kind, Kind::User);
    client(json!({"notification_permission": "authorized", "notification_alerts": "banner"}));
    assert_eq!(
        w.find("Notifications").detail,
        "Banners allowed · not tested yet"
    );
    fs::write(
        state.join("notification-health.json"),
        json!({"key": "k", "sent_at": 970, "acked_at": 971, "delivered": true}).to_string(),
    )
    .unwrap();
    let tested = w.find("Notifications");
    assert_eq!(
        (tested.evidence, tested.tested_at),
        (Some(crate::Evidence::Tested), Some(971.0))
    );
    fs::write(
        state.join("notification-health.json"),
        json!({"key": "k", "sent_at": 900}).to_string(),
    )
    .unwrap();
    assert_eq!(
        w.find("Notifications").remedy.unwrap().op.as_deref(),
        Some("notifications.test")
    );
    fs::write(w.pacer.join("settings.json"), r#"{"notifications":"off"}"#).unwrap();
    assert_eq!(w.find("Notifications").detail, "Notifications are off");
}

#[cfg(target_os = "macos")]
#[test]
fn removable_volumes_use_the_probe_seam_and_signing_matters_only_with_a_volume_repo() {
    let w = world();
    assert_eq!(
        w.find("Removable volume access").detail,
        "No registered repositories on removable volumes."
    );
    assert!(w.probes.ran.lock().unwrap().is_empty());
    fs::create_dir_all(w.pacer.join("state")).unwrap();
    fs::write(
        w.pacer.join("state/repos.json"),
        json!({"r": {"path": "/Volumes/Disk/repo"}}).to_string(),
    )
    .unwrap();
    *w.probes.reply.lock().unwrap() = Ran {
        code: Some(1),
        stderr: "ls: Operation not permitted".into(),
        ..Ran::default()
    };
    let check = w.find("Removable volume access");
    assert_eq!(check.level, Level::Warn);
    assert!(check.detail.contains("access denied"));
    assert!(
        check
            .remedy
            .unwrap()
            .url
            .unwrap()
            .starts_with("x-apple.systempreferences:")
    );
    assert!(
        w.probes
            .ran
            .lock()
            .unwrap()
            .iter()
            .any(|argv| argv[0] == "/usr/bin/codesign")
    );
}

#[test]
fn the_report_is_stored_private_and_a_second_run_changes_only_the_report() {
    let w = world();
    let env = w.env();
    let run = || {
        let found = ops::run_checks(&crate::checks::standard(), Arc::clone(&env));
        let report =
            store::build_report(&env.ctx, &found, crate::checks::planner_target(&env)).unwrap();
        store::store(&env.ctx, &report).unwrap();
        report
    };
    let first = run();
    let before = tree(&w.pacer);
    let second = run();
    assert_eq!(tree(&w.pacer), before);
    assert_eq!(first, second);
    assert_eq!(second["checkedAt"], 1000);
    assert_eq!(second["planner"], "claude-code");
    assert_eq!(second["repairAvailable"], true);
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(store::report_path(&env.ctx))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let stored: Value =
        serde_json::from_slice(&fs::read(store::report_path(&env.ctx)).unwrap()).unwrap();
    assert_eq!(stored, second);
}

#[test]
fn a_missing_strategy_fails_with_the_init_fix() {
    let w = world();
    fs::remove_file(w.pacer.join("strategy.yaml")).unwrap();
    let check = w.find("Strategy");
    assert_eq!(
        (check.level, check.fix.as_deref()),
        (Level::Fail, Some("pacer init"))
    );
}

#[test]
fn an_orca_sourced_planner_account_resolves_its_folder_for_the_remedy_and_repair() {
    let mut w = world();
    let orca = w.home.join("orca-data");
    w.env
        .insert("ORCA_USER_DATA_PATH".into(), orca.display().to_string());
    fs::write(
        w.pacer.join("strategy.yaml"),
        "planner: claude-code#work\naccounts:\n  claude: {kind: claude}\n  work: {kind: claude, orca_account: work}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n",
    )
    .unwrap();
    // The Orca home does not exist yet: nothing to repair into.
    let env = w.env();
    assert!(!crate::checks::planner_target(&env).unwrap().1);
    let home = orca.join("claude-profiles/work/home");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("settings.json"), r#"{"hooks":{}}"#).unwrap();
    assert!(crate::checks::planner_target(&w.env()).unwrap().1);
    let hooks = w.find("Claude hook configuration");
    assert_eq!(hooks.level, Level::Warn);
    let remedy = hooks.remedy.unwrap();
    assert_eq!(remedy.op.as_deref(), Some("agent.preview"));
    assert_eq!(remedy.params.unwrap()["agent"], "claude-code");
}

#[test]
fn the_legacy_notification_setting_is_read_and_never_written() {
    let mut w = world();
    let orca = w.home.join("orca-data");
    w.env
        .insert("PACER_ORCA_USER_DATA".into(), orca.display().to_string());
    let legacy = orca.join("plugins-data/lamtuanvu.pacer");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("settings.json"), r#"{"notifications":"off"}"#).unwrap();
    let before = tree(&w.home);
    assert_eq!(w.find("Notifications").detail, "Notifications are off");
    assert_eq!(tree(&w.home), before);
    fs::write(w.pacer.join("settings.json"), r#"{"notifications":"all"}"#).unwrap();
    assert_ne!(w.find("Notifications").detail, "Notifications are off");
}

#[test]
fn activity_and_update_report_from_cached_files_only() {
    let w = world();
    assert_eq!(w.find("Activity").detail, "calendar pace");
    let bins: Vec<u8> = vec![0; 168];
    let mut active = vec![false; 168];
    active[10] = true;
    fs::write(
        w.pacer.join("activity.json"),
        json!({"builtAt": 1, "days": 12, "bins": bins, "active": active}).to_string(),
    )
    .unwrap();
    assert_eq!(w.find("Activity").detail, "learned from 12 days");
    assert!(!w.run().iter().any(|c| c.name == "Update"));
    fs::write(
        w.pacer.join("update-check.json"),
        json!({"checkedAt": 1000, "latest": "9.9.9", "current": "1.0.0"}).to_string(),
    )
    .unwrap();
    let update = w.find("Update");
    assert_eq!(
        (update.level, update.fix.as_deref()),
        (Level::Info, Some("pacer update"))
    );
    fs::write(
        w.pacer.join("update-check.json"),
        json!({"checkedAt": 1000, "latest": "1.0.0", "current": "1.0.0"}).to_string(),
    )
    .unwrap();
    assert_eq!(w.find("Update").level, Level::Ok);
}

#[test]
fn a_whole_number_tested_at_prints_without_a_fraction() {
    let mut check = Check::ok("n", "d");
    check.tested_at = Some(1_700_000_000.0);
    assert!(
        serde_json::to_string(&check)
            .unwrap()
            .contains("\"tested_at\":1700000000}")
    );
    check.tested_at = Some(1.5);
    assert!(
        serde_json::to_string(&check)
            .unwrap()
            .contains("\"tested_at\":1.5")
    );
}
