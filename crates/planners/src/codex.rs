//! Codex: the pacer skill, a policy block in `AGENTS.md`, hooks in `hooks.json` and an optional
//! MCP table in `config.toml` (`plugins/pacer-planners/codex.ts`).
use crate::{mcp, skill, text::policy_text};
use pacer_agent_connect::{
    blocks::{BlockStyle, remove_block, upsert_block},
    engine::PreviewFiles,
    fsx::shell_command,
    hookjson::{HookFormat, HookSpec, edit_hooks_file},
    plan::{Plan, PlanEnv},
    undo::{UndoOp, remove_toml_table},
};
use pacer_foundation::api::CoreError;
use std::path::Path;

const TABLE: &str = "mcp_servers.pacer";

fn is_mcp_op(op: &UndoOp) -> bool {
    matches!(op, UndoOp::TomlTable { table } if table == TABLE)
        || matches!(
            op,
            UndoOp::Block {
                style: BlockStyle::Hash,
                ..
            }
        )
}

pub fn mcp_block(argv: &[String]) -> String {
    let (command, rest) = argv
        .split_first()
        .map_or(("", &[][..]), |(c, r)| (c.as_str(), r));
    let mut args: Vec<&str> = rest.iter().map(String::as_str).collect();
    args.push("mcp");
    let quoted = |s: &str| pacer_agent_connect::render::pretty(&serde_json::json!(s));
    format!(
        "[mcp_servers.pacer]\ncommand = {}\nargs = [{}]\n",
        quoted(command),
        args.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(",")
    )
}

/// `/^\[mcp_servers\.("pacer"|pacer)\]/m`
fn defines_table(text: &str) -> bool {
    crate::js::line_starts(text).into_iter().any(|i| {
        let line = &text[i..];
        line.starts_with("[mcp_servers.pacer]") || line.starts_with("[mcp_servers.\"pacer\"]")
    })
}

/// `!!Bun.TOML.parse(text).mcp_servers?.pacer`
fn table_present(text: &str) -> Result<bool, CoreError> {
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        CoreError::new(pacer_foundation::api::Code::InvalidInput, e.to_string())
    })?;
    Ok(doc
        .get("mcp_servers")
        .and_then(|s| s.get("pacer"))
        .is_some_and(|v| {
            !matches!(v, toml::Value::Boolean(false) | toml::Value::Integer(0))
                && v.as_str() != Some("")
        }))
}

fn specs(argv: &[String]) -> Vec<HookSpec> {
    let command = |tail: &[&str]| {
        let mut full = argv.to_vec();
        full.extend(tail.iter().map(|s| s.to_string()));
        shell_command(&full)
    };
    vec![
        HookSpec {
            event: "SessionStart".into(),
            command: command(&["status", "--hook", "codex"]),
            timeout: Some(15),
            status_message: Some("Checking subscription budgets".into()),
            ..HookSpec::default()
        },
        HookSpec {
            event: "PreToolUse".into(),
            matcher: Some("spawn_agent".into()),
            command: command(&["guard", "--planner", "codex"]),
            timeout: Some(15),
            ..HookSpec::default()
        },
        HookSpec {
            event: "Stop".into(),
            command: command(&["msg", "hook", "stop", "--planner", "codex"]),
            timeout: Some(10),
            ..HookSpec::default()
        },
        HookSpec {
            event: "UserPromptSubmit".into(),
            command: command(&["msg", "hook", "prompt", "--planner", "codex"]),
            timeout: Some(10),
            ..HookSpec::default()
        },
    ]
}

pub fn folder(env: &PlanEnv) -> String {
    env.folder
        .clone()
        .unwrap_or_else(|| skill::join(&env.home, &[".codex"]))
}

pub fn plan(plan: &mut Plan) -> Result<(), CoreError> {
    let dir = folder(&plan.env);
    let argv = plan.env.pacer_argv.clone();
    let config = skill::join(&dir, &["config.toml"]);
    let owns_table = plan.record.files.iter().any(|f| {
        f.path == config
            && f.undo
                .iter()
                .any(|op| matches!(op, UndoOp::TomlTable { table } if table == TABLE))
    });
    if plan.env.mcp == Some(false) && plan.read(&config)?.is_some() {
        let edit = mcp::no_mcp_edit(plan, &config, &is_mcp_op, |old| {
            Ok(remove_toml_table(
                &remove_block(old, BlockStyle::Hash)?,
                TABLE,
            ))
        });
        plan.edit(&config, edit, vec![], None)?;
    }
    if plan.env.mcp == Some(true) {
        let mut notes: Vec<String> = Vec::new();
        plan.edit(
            &config,
            |old| {
                let text = old.unwrap_or_default();
                let bare = remove_block(text, BlockStyle::Hash)?;
                if defines_table(&bare) {
                    if owns_table {
                        let without = remove_toml_table(&bare, TABLE);
                        return upsert_block(&without, &mcp_block(&argv), BlockStyle::Hash);
                    }
                    notes.push("already defines [mcp_servers.pacer]; left it unchanged".into());
                    return Ok(text.to_string());
                }
                upsert_block(text, &mcp_block(&argv), BlockStyle::Hash)
            },
            vec![
                UndoOp::Block {
                    style: BlockStyle::Hash,
                    restore: None,
                },
                UndoOp::TomlTable {
                    table: TABLE.into(),
                },
            ],
            None,
        )?;
        plan.notes.extend(notes);
    }
    mcp::drop_stale_entry(plan, &config, &is_mcp_op, &table_present)?;

    let skills = plan.env.skill_folder.clone().unwrap_or_else(|| dir.clone());
    skill::install_skill(plan, &skills)?;
    plan.edit(
        &skill::join(&dir, &["AGENTS.md"]),
        |old| {
            upsert_block(
                old.unwrap_or_default(),
                &policy_text("codex"),
                BlockStyle::Md,
            )
        },
        vec![UndoOp::Block {
            style: BlockStyle::Md,
            restore: None,
        }],
        None,
    )?;
    let specs = specs(&argv);
    let commands = specs.iter().map(|s| s.command.clone()).collect();
    plan.edit(
        &skill::join(&dir, &["hooks.json"]),
        |old| edit_hooks_file(old, HookFormat::Claude, &specs, "codex"),
        vec![UndoOp::Hooks {
            format: HookFormat::Claude,
            commands,
            restore: vec![],
        }],
        None,
    )?;
    plan.notes.push(
        "Codex may ask you to review and trust the new pacer hooks the next time it starts.".into(),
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
            .join("AGENTS.md")
            .to_string_lossy()
            .into_owned(),
    );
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
