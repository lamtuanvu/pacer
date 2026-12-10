//! Cursor: the pacer skill, hooks in `hooks.json` and an optional MCP entry in `mcp.json`
//! (`plugins/pacer-planners/cursor.ts`).
use crate::{mcp, skill};
use pacer_agent_connect::{
    engine::PreviewFiles,
    fsx::shell_command,
    hookjson::{HookFormat, HookSpec, edit_hooks_file},
    jsonc::{get_member, remove_member, set_member},
    plan::{Plan, PlanEnv},
    render::pretty,
    undo::UndoOp,
};
use pacer_foundation::api::CoreError;
use serde_json::json;
use std::path::Path;

fn member() -> Vec<String> {
    vec!["mcpServers".into(), "pacer".into()]
}

fn is_mcp_op(op: &UndoOp) -> bool {
    matches!(op, UndoOp::JsonMember { path, .. } if *path == member())
}

pub fn folder(env: &PlanEnv) -> String {
    env.folder
        .clone()
        .unwrap_or_else(|| skill::join(&env.home, &[".cursor"]))
}

pub fn plan(plan: &mut Plan) -> Result<(), CoreError> {
    let dir = folder(&plan.env);
    let argv = plan.env.pacer_argv.clone();
    let server = json!({
        "command": argv.first().cloned().unwrap_or_default(),
        "args": argv.iter().skip(1).cloned().chain(["mcp".to_string()]).collect::<Vec<_>>(),
    });
    let path = skill::join(&dir, &["mcp.json"]);
    if plan.env.mcp == Some(false) && plan.read(&path)?.is_some() {
        let edit = mcp::no_mcp_edit(plan, &path, &is_mcp_op, |old| remove_member(old, &member()));
        plan.edit(&path, edit, vec![], None)?;
    }
    if plan.env.mcp == Some(true) {
        let old = plan.read(&path)?;
        let mut drop_empty = None;
        let text = match old.as_deref() {
            Some(text) if !crate::js::trim(text).is_empty() => {
                get_member(text, &["mcpServers".to_string()]).and_then(|found| {
                    if found.is_none() {
                        drop_empty = Some(vec!["mcpServers".to_string()]);
                    }
                    set_member(text, &member(), &server)
                })
            }
            _ => {
                drop_empty = Some(vec!["mcpServers".to_string()]);
                Ok(pretty(&json!({"mcpServers": {"pacer": server}})) + "\n")
            }
        };
        let undo = UndoOp::JsonMember {
            path: member(),
            drop_empty,
        };
        plan.edit(&path, |_| text, vec![undo], None)?;
    }
    mcp::drop_stale_entry(plan, &path, &is_mcp_op, &|text| {
        Ok(get_member(text, &member())?.is_some())
    })?;

    skill::install_skill(plan, &dir)?;
    let command = |tail: &[&str]| {
        let mut full = argv.clone();
        full.extend(tail.iter().map(|s| s.to_string()));
        shell_command(&full)
    };
    let specs = vec![
        HookSpec {
            event: "sessionStart".into(),
            command: command(&["session-start", "--planner", "cursor"]),
            timeout: Some(15),
            ..HookSpec::default()
        },
        HookSpec {
            event: "subagentStart".into(),
            command: command(&["guard", "--planner", "cursor"]),
            timeout: Some(15),
            ..HookSpec::default()
        },
    ];
    let commands = specs.iter().map(|s| s.command.clone()).collect();
    plan.edit(
        &skill::join(&dir, &["hooks.json"]),
        |old| edit_hooks_file(old, HookFormat::Cursor, &specs, "cursor"),
        vec![UndoOp::Hooks {
            format: HookFormat::Cursor,
            commands,
            restore: vec![],
        }],
        None,
    )?;
    plan.notes.push(
        "Cursor has no user rule file; pacer's policy arrives through the sessionStart hook."
            .into(),
    );
    Ok(())
}

pub fn preview(env: &PlanEnv) -> PreviewFiles {
    let dir = folder(env);
    let skills = env.skill_folder.clone().unwrap_or_else(|| dir.clone());
    let texts = skill::plugin_skill_texts(env, &skills);
    let mut files = vec![skill::pacer_skill_path(&skills)];
    files.extend(texts.iter().map(|(p, _)| p.clone()));
    files.push(
        Path::new(&dir)
            .join("hooks.json")
            .to_string_lossy()
            .into_owned(),
    );
    PreviewFiles {
        files,
        skill_texts: texts.into_iter().collect(),
        ..PreviewFiles::default()
    }
}
