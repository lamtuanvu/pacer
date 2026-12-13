//! OpenCode: the pacer skill, a policy block in `AGENTS.md` and an optional MCP entry in the
//! OpenCode config (`plugins/pacer-planners/opencode.ts`). Its guard is policy only.
use crate::{mcp, skill, text::policy_text};
use pacer_agent_connect::{
    blocks::{BlockStyle, upsert_block},
    engine::PreviewFiles,
    jsonc::{get_member, remove_member, set_member},
    plan::{Plan, PlanEnv},
    render::pretty,
    undo::UndoOp,
};
use pacer_foundation::api::CoreError;
use serde_json::json;
use std::path::Path;

fn member() -> Vec<String> {
    vec!["mcp".into(), "pacer".into()]
}

fn is_mcp_op(op: &UndoOp) -> bool {
    matches!(op, UndoOp::JsonMember { path, .. } if *path == member())
}

pub fn folder(env: &PlanEnv) -> String {
    env.folder
        .clone()
        .unwrap_or_else(|| skill::join(&env.home, &[".config", "opencode"]))
}

pub fn plan(plan: &mut Plan) -> Result<(), CoreError> {
    let dir = folder(&plan.env);
    let jsonc = skill::join(&dir, &["opencode.jsonc"]);
    let config = if plan.read(&jsonc)?.is_some() {
        jsonc
    } else {
        skill::join(&dir, &["opencode.json"])
    };
    plan.edit(
        &skill::join(&dir, &["AGENTS.md"]),
        |old| {
            upsert_block(
                old.unwrap_or_default(),
                &policy_text("opencode"),
                BlockStyle::Md,
            )
        },
        vec![UndoOp::Block {
            style: BlockStyle::Md,
            restore: None,
        }],
        None,
    )?;
    skill::install_skill(plan, &dir)?;
    let argv = plan.env.pacer_argv.clone();
    let pacer = json!({
        "type": "local",
        "command": argv.iter().cloned().chain(["mcp".to_string()]).collect::<Vec<_>>(),
        "enabled": true,
    });
    if plan.env.mcp == Some(false) && plan.read(&config)?.is_some() {
        let edit = mcp::no_mcp_edit(plan, &config, &is_mcp_op, |old| {
            remove_member(old, &member())
        });
        plan.edit(&config, edit, vec![], None)?;
    }
    if plan.env.mcp == Some(true) {
        let old = plan.read(&config)?;
        let mut drop_empty = None;
        let text = match old.as_deref() {
            Some(text) if !crate::js::trim(text).is_empty() => {
                get_member(text, &["mcp".to_string()]).and_then(|found| {
                    if found.is_none() {
                        drop_empty = Some(vec!["mcp".to_string()]);
                    }
                    set_member(text, &member(), &pacer)
                })
            }
            _ => {
                drop_empty = Some(vec!["mcp".to_string()]);
                Ok(pretty(
                    &json!({"$schema": "https://opencode.ai/config.json", "mcp": {"pacer": pacer}}),
                ) + "\n")
            }
        };
        let undo = UndoOp::JsonMember {
            path: member(),
            drop_empty,
        };
        plan.edit(&config, |_| text, vec![undo], None)?;
    }
    plan.notes
        .push("OpenCode guard is policy-only; policy and skill installed; MCP is optional.".into());
    mcp::drop_stale_entry(plan, &config, &is_mcp_op, &|text| {
        Ok(get_member(text, &member())?.is_some())
    })?;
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
            .join("AGENTS.md")
            .to_string_lossy()
            .into_owned(),
    );
    PreviewFiles {
        files,
        skill_texts: texts.into_iter().collect(),
        ..PreviewFiles::default()
    }
}
