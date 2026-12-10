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
use std::{collections::HashMap, fs, path::PathBuf, sync::Arc, sync::Mutex};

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
        StrategyTargets.target(ctx, agent, strict)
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
    let ctx = Ctx::with(home.clone(), pacer_home, HashMap::new(), 1_700_000_000.0);
    let skills = |list: Vec<PlanSkill>| {
        Registry::with_targets(
            planners(),
            Arc::new(WithSkills(Mutex::new(Some((list, vec![]))))),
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
