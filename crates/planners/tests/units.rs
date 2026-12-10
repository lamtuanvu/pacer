#![allow(clippy::expect_used, clippy::unwrap_used, clippy::result_large_err)]
//! Plugin skills, version detection and the glob used by `fs.list`.
use pacer_agent_connect::{
    ops::{Registry, SkillList, Target, Targets, run_effect},
    plan::{PlanSkill, glob_match},
};
use pacer_foundation::{api::CoreError, ctx::Ctx};
use pacer_planners::{
    check::{detect, first_version},
    planners,
    skill::render_plugin_skill,
    target::StrategyTargets,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

fn skill(v: &Value) -> PlanSkill {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    PlanSkill {
        plugin: s("plugin"),
        name: s("name"),
        installed_name: s("installedName"),
        description: s("description"),
        body: s("body"),
    }
}

#[test]
fn plugin_skill_files_match_the_typescript_renderer() {
    // A lone surrogate cannot be a Rust string; the TypeScript file recorded it as U+FFFD.
    let raw = include_str!("../../../test/fixtures/install/plugin-skills.json")
        .replace("\\ud800", "\u{fffd}");
    let fixture: Value = serde_json::from_str(&raw).expect("fixture");
    for case in fixture["cases"].as_array().expect("cases") {
        assert_eq!(
            render_plugin_skill(&skill(&case["skill"])),
            case["text"].as_str().expect("text"),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn versions_and_detection() {
    assert_eq!(first_version("claude 2.1.7 (x)").as_deref(), Some("2.1.7"));
    assert_eq!(first_version("v10.20").as_deref(), Some("10.20"));
    assert_eq!(first_version("1.x 3"), None);
    let found = detect("codex", Some(("codex", "/bin/codex")), &|| {
        Some((0, "codex-cli 0.9.1\n".into(), String::new()))
    });
    assert!(found.found);
    assert_eq!(found.version.as_deref(), Some("0.9.1"));
    let failed = detect("codex", Some(("codex", "/bin/codex")), &|| {
        Some((1, "9.9.9".into(), String::new()))
    });
    assert_eq!(
        failed.version, None,
        "a failing probe leaves the version unknown"
    );
    let cursor = detect("cursor", Some(("cursor", "/bin/cursor")), &|| {
        panic!("cursor is never probed")
    });
    assert!(cursor.found && cursor.version.is_none());
    let missing = detect("opencode", None, &|| None);
    assert!(!missing.found);
    assert_eq!(missing.install_hint, Some("brew install opencode"));
}

#[test]
fn glob_matches_a_single_segment() {
    assert!(glob_match("*.md", "a.md"));
    assert!(glob_match("a*c*", "abcd"));
    assert!(!glob_match("*.md", "a.mdx"));
    assert!(glob_match("exact", "exact"));
    assert!(!glob_match("a*", "ba"));
}

/// The strategy targets with a fixed plugin skill list.
struct WithSkills(Mutex<Option<SkillList>>);
impl Targets for WithSkills {
    fn target(&self, ctx: &Ctx, agent: &str, strict: bool) -> Result<Target, CoreError> {
        StrategyTargets::default().target(ctx, agent, strict)
    }
    fn skills(&self, _: &Ctx) -> Option<SkillList> {
        self.0.lock().expect("lock").clone()
    }
}

fn plugin(name: &str, body: &str) -> PlanSkill {
    PlanSkill {
        plugin: "fx".into(),
        name: name.into(),
        installed_name: format!("fx-{name}"),
        description: "d".into(),
        body: body.into(),
    }
}

#[test]
fn plugin_skills_install_keep_the_edited_and_retire_the_gone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let pacer_home = dir.path().join("pacer");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&pacer_home).expect("pacer");
    let env = HashMap::from([("PACER_BIN".to_string(), "/opt/pacer/bin/pacer".to_string())]);
    let ctx = Ctx::with(home.clone(), pacer_home, env, 1_700_000_000.0);
    let skills = |list: Vec<PlanSkill>| {
        Registry::with_targets(
            planners(),
            Arc::new(WithSkills(Mutex::new(Some(
                pacer_agent_connect::ops::SkillList {
                    skills: list,
                    keep: vec![],
                    notes: vec![],
                },
            )))),
        )
    };
    let connect = |registry: &Registry| {
        let preview = run_effect(
            &ctx,
            registry,
            &json!({"kind": "preview", "params": {"agent": "codex", "pacerArgv": ["pacer"]}}),
        )
        .expect("preview");
        run_effect(
            &ctx,
            registry,
            &json!({"kind": "connect", "params": {"agent": "codex", "pacerArgv": ["pacer"], "consent": true, "previewRevision": preview["revision"]}}),
        )
    };
    let path = |n: &str| -> PathBuf { home.join(format!(".codex/skills/fx-{n}/SKILL.md")) };
    let out = connect(&skills(vec![plugin("a", "A\n"), plugin("b", "B\n")]));
    assert!(out.is_ok(), "{out:?}");
    assert!(path("a").exists() && path("b").exists());
    // The person edits b and a plugin file that pacer never wrote appears: both stay.
    fs::write(path("b"), "mine\n").expect("edit");
    fs::create_dir_all(home.join(".codex/skills/fx-c")).expect("mkdir");
    fs::write(path("c"), "theirs\n").expect("c");
    let out = connect(&skills(vec![plugin("c", "C\n")]));
    assert!(out.is_ok(), "{out:?}");
    assert!(!path("a").exists(), "an unedited retired skill goes");
    assert_eq!(fs::read_to_string(path("b")).expect("b"), "mine\n");
    assert_eq!(fs::read_to_string(path("c")).expect("c"), "theirs\n");
}

// ---- roots, status-line sources, command environment, dev binaries ---------------------------

struct Temp {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    pacer_home: PathBuf,
}

fn temp() -> Temp {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canon");
    let home = root.join("Users/test");
    let pacer_home = home.join(".pacer");
    fs::create_dir_all(&pacer_home).expect("mkdir");
    Temp {
        _dir: dir,
        root,
        home,
        pacer_home,
    }
}

fn ctx_with(t: &Temp, env: &[(&str, String)]) -> Ctx {
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    Ctx::with(t.home.clone(), t.pacer_home.clone(), env, 1_700_000_000.0)
}

fn strategy(t: &Temp, home: &str) {
    fs::write(
        t.pacer_home.join("strategy.yaml"),
        format!("planner: codex#x\naccounts:\n  x:\n    kind: codex\n    home: {home}\nrunners:\n  codex#x: {{}}\n"),
    )
    .expect("strategy");
}

#[test]
fn dangerous_roots_are_never_trusted() {
    use pacer_agent_connect::ops::trusted_roots;
    let t = temp();
    let parent = t.root.join("Users");
    for bad in [
        parent.to_string_lossy().into_owned(),
        t.home.join(".ssh").to_string_lossy().into_owned(),
        t.home.join(".gnupg").to_string_lossy().into_owned(),
        t.home
            .join("Library/Keychains")
            .to_string_lossy()
            .into_owned(),
        t.pacer_home.join("secrets").to_string_lossy().into_owned(),
        t.home.to_string_lossy().into_owned(),
    ] {
        strategy(&t, &bad);
        let ctx = ctx_with(&t, &[]);
        let roots = trusted_roots(&ctx, &StrategyTargets::default());
        assert!(!roots.contains(&PathBuf::from(&bad)), "{bad}: {roots:?}");
    }
    // The same filter applies to CODEX_HOME and the default OpenCode folder.
    fs::remove_file(t.pacer_home.join("strategy.yaml")).expect("rm");
    for (var, value) in [
        ("CODEX_HOME", parent.to_string_lossy().into_owned()),
        (
            "CODEX_HOME",
            t.home.join(".ssh").to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME",
            t.home.join(".ssh/..").to_string_lossy().into_owned(),
        ),
    ] {
        let ctx = ctx_with(&t, &[(var, value.clone())]);
        let roots = trusted_roots(&ctx, &StrategyTargets::default());
        assert!(
            !roots.contains(&PathBuf::from(&value)),
            "{var}={value}: {roots:?}"
        );
        assert!(
            roots
                .iter()
                .all(|r| !r.components().any(|c| c.as_os_str() == "..")),
            "{roots:?}"
        );
    }
    let ctx = ctx_with(
        &t,
        &[(
            "XDG_CONFIG_HOME",
            t.home.join(".ssh").to_string_lossy().into_owned(),
        )],
    );
    let roots = trusted_roots(&ctx, &StrategyTargets::default());
    assert!(
        !roots.iter().any(|r| r.starts_with(t.home.join(".ssh"))),
        "{roots:?}"
    );
    assert!(roots.contains(&t.home.join(".claude")));
}

fn script(path: &Path, mode: u32) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, "#!/bin/sh\necho line\n").expect("write");
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).expect("chmod");
}

#[test]
fn status_line_scripts_are_admitted_only_when_safe() {
    use pacer_planners::claude::selected_source;
    let t = temp();
    let home = t.home.to_string_lossy().into_owned();
    let folder = t.home.join(".claude").to_string_lossy().into_owned();
    let pick = |p: &Path| selected_source(&home, &t.pacer_home, &folder, &p.to_string_lossy());
    let outside = t.home.join("bin/line.sh");
    script(&outside, 0o755);
    assert!(
        pick(&outside).is_some(),
        "an executable script outside the folder"
    );
    let inside = t.home.join(".claude/line");
    script(&inside, 0o644);
    assert!(
        pick(&inside).is_some(),
        "anything regular inside the folder"
    );
    let plain = t.home.join("bin/notes");
    script(&plain, 0o644);
    assert!(pick(&plain).is_none(), "not executable and not .sh");
    for bad in [
        t.home.join(".ssh/x.sh"),
        t.home.join("bin/.env"),
        t.home.join("bin/credentials.sh"),
        t.pacer_home.join("secrets/s.sh"),
        t.home.join(".codex/line.sh"),
        t.pacer_home.join("accounts/a/line.sh"),
    ] {
        script(&bad, 0o755);
        assert!(pick(&bad).is_none(), "{}", bad.display());
    }
    let hard = t.home.join("bin/hard.sh");
    fs::hard_link(&outside, &hard).expect("link");
    assert!(pick(&hard).is_none() && pick(&outside).is_none(), "nlink 2");
    fs::remove_file(&hard).expect("rm");
    let link = t.home.join("bin/link.sh");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    assert!(pick(&link).is_none(), "a symbolic link");
    assert!(pick(Path::new("relative.sh")).is_none());
}

#[test]
fn an_account_folders_status_line_script_is_a_recovery_source() {
    let t = temp();
    let work = t.home.join("work-claude");
    fs::create_dir_all(&work).expect("mkdir");
    let line = t.home.join("bin/line.sh");
    script(&line, 0o755);
    fs::write(
        work.join("settings.json"),
        format!(
            "{{\"statusLine\": {{\"type\": \"command\", \"command\": \"{}\"}}}}",
            line.display()
        ),
    )
    .expect("settings");
    fs::write(
        t.pacer_home.join("strategy.yaml"),
        format!("planner: claude-code#w\naccounts:\n  w:\n    kind: claude\n    home: {}\nrunners:\n  claude-code#w: {{}}\n", work.display()),
    )
    .expect("strategy");
    let sources = StrategyTargets::default().sources(&ctx_with(&t, &[]));
    assert_eq!(sources, vec![line]);
}

#[test]
fn agent_commands_run_with_the_contexts_home_and_environment() {
    let t = temp();
    let bin = t.root.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let marker = t.root.join("marker");
    let stub = bin.join("claude");
    fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"HOME=$HOME PWD_OK=${{CTX_VAR}}\" >> '{}'\nexit 1\n",
            marker.display()
        ),
    )
    .expect("stub");
    fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    let ctx = ctx_with(
        &t,
        &[
            ("PATH", bin.to_string_lossy().into_owned()),
            ("PACER_BIN", "/opt/pacer/bin/pacer".into()),
            ("CTX_VAR", "from-ctx".into()),
        ],
    );
    let registry = pacer_planners::registry();
    let preview = run_effect(
        &ctx,
        &registry,
        &json!({"kind": "preview", "params": {"agent": "claude-code"}}),
    )
    .expect("preview");
    run_effect(
        &ctx,
        &registry,
        &json!({"kind": "connect", "params": {"agent": "claude-code", "consent": true, "preview_revision": preview["revision"]}}),
    )
    .expect("connect");
    let seen = fs::read_to_string(&marker).expect("the stub ran");
    assert!(
        seen.contains(&format!("HOME={}", t.home.display())),
        "{seen}"
    );
    assert!(seen.contains("PWD_OK=from-ctx"), "{seen}");
}

#[test]
fn a_dev_binary_is_never_the_hook_command() {
    let t = temp();
    let registry = pacer_planners::registry();
    let ctx = ctx_with(&t, &[]);
    let err = run_effect(
        &ctx,
        &registry,
        &json!({"kind": "preview", "params": {"agent": "codex"}}),
    )
    .expect_err("the test binary lives in a cargo target directory");
    assert!(
        err.message.contains("Refusing to install command"),
        "{}",
        err.message
    );
    let ctx = ctx_with(&t, &[("PACER_BIN", "/opt/pacer/bin/pacer".into())]);
    assert!(
        run_effect(
            &ctx,
            &registry,
            &json!({"kind": "preview", "params": {"agent": "codex"}})
        )
        .is_ok()
    );
}

#[test]
fn aliases_of_home_and_private_trees_are_refused_by_file_identity() {
    use pacer_agent_connect::ops::trusted_roots;
    let t = temp();
    let ssh = t.home.join(".ssh");
    fs::create_dir_all(&ssh).expect("ssh");
    let link = t.root.join("alias-home");
    std::os::unix::fs::symlink(&t.home, &link).expect("symlink");
    let up = t.root.join("alias-up");
    std::os::unix::fs::symlink(t.root.join("Users"), &up).expect("symlink");
    let ssh_link = t.root.join("alias-ssh");
    std::os::unix::fs::symlink(&ssh, &ssh_link).expect("symlink");
    let mut aliases = vec![link, up, ssh_link];
    // The macOS system data volume mount, spelled from parts.
    let data = PathBuf::from("/System").join("Volumes").join("Data");
    if cfg!(target_os = "macos") && data.exists() {
        aliases.push(data.join(t.home.strip_prefix("/").expect("abs")));
        aliases.push(data.join(t.root.join("Users").strip_prefix("/").expect("abs")));
        aliases.push(data.join(ssh.strip_prefix("/").expect("abs")));
    }
    for alias in aliases {
        let value = alias.to_string_lossy().into_owned();
        strategy(&t, &value);
        let roots = trusted_roots(&ctx_with(&t, &[]), &StrategyTargets::default());
        assert!(!roots.contains(&alias), "strategy home {value}: {roots:?}");
        fs::remove_file(t.pacer_home.join("strategy.yaml")).expect("rm");
        let roots = trusted_roots(
            &ctx_with(&t, &[("CODEX_HOME", value.clone())]),
            &StrategyTargets::default(),
        );
        assert!(!roots.contains(&alias), "CODEX_HOME {value}: {roots:?}");
    }
}
