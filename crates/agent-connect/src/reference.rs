//! A minimal planner for `claude-code`, compiled only into this crate's unit tests, so the
//! engine can be exercised without the real adapters (`pacer-planners`). It writes a skill file and two hooks into `settings.json`.
use crate::engine::{Planner, PreviewFiles};
use crate::fsx::shell_command;
use crate::hookjson::{HookFormat, HookSpec, edit_hooks_file};
use crate::plan::{Plan, PlanEnv};
use crate::undo::UndoOp;
use pacer_foundation::api::CoreError;
use std::path::Path;

pub struct ReferencePlanner;

pub const SKILL_TEXT: &str = "---\nname: pacer\n---\n\nReference skill.\n";

fn folder(env: &PlanEnv) -> String {
    env.folder.clone().unwrap_or_default()
}

fn specs(env: &PlanEnv) -> Vec<HookSpec> {
    let command = |tail: &[&str]| {
        let mut argv = env.pacer_argv.clone();
        argv.extend(tail.iter().map(|s| s.to_string()));
        shell_command(&argv)
    };
    vec![
        HookSpec {
            event: "SessionStart".into(),
            command: command(&["status", "--hook", "claude-code"]),
            timeout: Some(15),
            status_message: Some("Checking subscription budgets".into()),
            ..HookSpec::default()
        },
        HookSpec {
            event: "PreToolUse".into(),
            matcher: Some("Agent|Task|Bash".into()),
            command: command(&["guard", "--planner", "claude-code"]),
            timeout: Some(15),
            ..HookSpec::default()
        },
    ]
}

impl Planner for ReferencePlanner {
    fn agent(&self) -> &str {
        "claude-code"
    }

    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        let dir = folder(&plan.env);
        let skill = Path::new(&dir).join("skills/pacer/SKILL.md");
        plan.create_if_absent(&skill.to_string_lossy(), SKILL_TEXT)?;
        let specs = specs(&plan.env);
        let commands = specs.iter().map(|s| s.command.clone()).collect();
        let settings = Path::new(&dir).join("settings.json");
        plan.edit(
            &settings.to_string_lossy(),
            |old| edit_hooks_file(old, HookFormat::Claude, &specs, "claude-code"),
            vec![UndoOp::Hooks {
                format: HookFormat::Claude,
                commands,
                restore: vec![],
            }],
            None,
        )?;
        Ok(())
    }

    fn preview_files(
        &self,
        env: &PlanEnv,
        _fs: &crate::fsio::Fs,
    ) -> Result<PreviewFiles, CoreError> {
        let dir = folder(env);
        let join = |p: &str| Path::new(&dir).join(p).to_string_lossy().into_owned();
        Ok(PreviewFiles {
            files: vec![join("skills/pacer/SKILL.md"), join("settings.json")],
            kept: vec![join("CLAUDE.md")],
            ..PreviewFiles::default()
        })
    }
}
