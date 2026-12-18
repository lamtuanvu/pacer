//! Claude Code: the pacer skill, a rules file, hooks and the status line in `settings.json`, an
//! optional MCP registration through the `claude` CLI (`plugins/pacer-planners/claude.ts`).
use crate::{js, mcp, skill, text::policy_text};
use pacer_agent_connect::{
    blocks::{BlockStyle, block_text, has_block, upsert_block},
    engine::PreviewFiles,
    fsio::Fs,
    fsx::shell_command,
    hookjson::{HookFormat, HookSpec, RemovedHook, remove_hooks, render_doc, upsert_hooks},
    jsonc::parse_jsonc,
    plan::{CmdResult, CommandRunner, Mode, Plan, PlanEnv},
    undo::{BlockRestore, UndoOp},
};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value, json};
use std::path::Path;

/// A planner failure: the TypeScript host reports these as `plugin_unavailable`.
fn conflict(message: String) -> CoreError {
    CoreError::new(Code::PluginUnavailable, message)
}

/// `~/x` and `$HOME/x` become absolute; anything with white space, or not absolute, is not a
/// script path.
pub fn resolve_script(command: &str, home: &str) -> Option<String> {
    if command.is_empty() || command.chars().any(js::is_space) {
        return None;
    }
    let path = if let Some(rest) = command.strip_prefix('~').filter(|r| r.starts_with('/')) {
        format!("{home}{rest}")
    } else if let Some(rest) = command.strip_prefix("$HOME").filter(|r| r.starts_with('/')) {
        format!("{home}{rest}")
    } else {
        command.to_string()
    };
    path.starts_with('/').then_some(path)
}

fn legacy_files(plan: &Plan, folder: &str) -> Result<Vec<String>, CoreError> {
    let mut files: Vec<String> = ["budget_status.py", "subagent_guard.py", "budget-status"]
        .iter()
        .map(|n| skill::join(folder, &["scripts/budget", n]))
        .collect();
    files.push(skill::join(folder, &["rules/model-delegation.md"]));
    files.extend(plan.list(&skill::join(folder, &["agents/delegation"]), "*.md")?);
    Ok(files)
}

/// The first line of `text` (at a multiline `^`) that starts with `prefix` and ends in `\n`:
/// the span of that line.
fn find_anchor(text: &str, prefix: &str) -> Option<(usize, usize)> {
    js::line_starts(text).into_iter().find_map(|start| {
        let line = &text[start..];
        if !line.starts_with(prefix) {
            return None;
        }
        let end = line.find('\n')?;
        Some((start, start + end + 1))
    })
}

/// `/^fi[\t ]*(?:\r?\n|$)/m` over `rest`: the offset and length of the first match.
fn find_fi(rest: &str) -> Option<(usize, usize)> {
    js::line_starts(rest).into_iter().find_map(|start| {
        let line = &rest[start..];
        let tail = line.strip_prefix("fi")?;
        let blanks = tail.len() - tail.trim_start_matches(['\t', ' ']).len();
        let after = &tail[blanks..];
        let consumed = if after.starts_with("\r\n") {
            2
        } else if after.starts_with('\n') {
            1
        } else if after.is_empty() || after.starts_with(js::is_terminator) {
            0
        } else {
            return None;
        };
        Some((start, 2 + blanks + consumed))
    })
}

/// Legacy blocks end at the next column-zero `fi`, leaving the surrounding shell intact.
fn legacy_block(text: &str, anchor: &str) -> Option<(usize, usize)> {
    let (start, matched_end) = find_anchor(text, anchor)?;
    let (at, len) = find_fi(&text[matched_end..])?;
    Some((start, matched_end + at + len))
}

const LEGACY_A: &str =
    "# Persist Claude's rate-limit windows for ~/.claude/scripts/budget/budget-status";
const LEGACY_B: &str = "# L4: cross-subscription pacing";

fn statusline_undo(text: &str) -> UndoOp {
    let mut restore: Vec<BlockRestore> = Vec::new();
    if !has_block(text, BlockStyle::Hash) {
        for anchor in [LEGACY_A, LEGACY_B] {
            let Some((start, end)) = legacy_block(text, anchor) else {
                continue;
            };
            let before = &text[..start];
            let mut lines: Vec<&str> = before.split_inclusive('\n').collect();
            let mut spacing = String::new();
            while lines.last().is_some_and(|l| js::trim(l).is_empty()) {
                spacing = format!("{}{spacing}", lines.pop().unwrap_or_default());
            }
            let kept = &before[..before.len() - spacing.len()];
            let anchor_line = kept.ends_with('\n').then(|| {
                kept[kept[..kept.len() - 1].rfind('\n').map_or(0, |i| i + 1)..].to_string()
            });
            restore.push(BlockRestore {
                text: text[start..end].to_string(),
                anchor: anchor_line,
                spacing: Some(spacing),
                at_marker: Some(text[start..].starts_with("# L4:")),
            });
        }
    }
    restore.sort_by_key(|r| text.find(&r.text).map_or(-1, |i| i as i64));
    UndoOp::Block {
        style: BlockStyle::Hash,
        restore: Some(restore),
    }
}

/// `/^input=\$\(cat\)\s*$/m`
fn reads_input(text: &str) -> bool {
    js::line_starts(text).into_iter().any(|start| {
        text[start..]
            .strip_prefix("input=$(cat)")
            .is_some_and(|rest| {
                rest.chars()
                    .take_while(|c| !js::is_terminator(*c))
                    .all(js::is_space)
            })
    })
}

/// A status line script that reads its input gets pacer's block; `None` when it does not.
pub fn edit_statusline_script(text: &str, command: &str) -> Result<Option<String>, CoreError> {
    if !reads_input(text) {
        return Ok(None);
    }
    let body = format!("printf '%s' \"$input\" | {command} statusline 2>/dev/null");
    if has_block(text, BlockStyle::Hash) {
        return upsert_block(text, &body, BlockStyle::Hash).map(Some);
    }
    let mut text = text.to_string();
    if let Some((start, end)) = legacy_block(&text, LEGACY_A) {
        text = format!("{}{}", &text[..start], &text[end..]);
    }
    let block = block_text(&body, BlockStyle::Hash);
    if let Some((start, end)) = legacy_block(&text, LEGACY_B) {
        return Ok(Some(format!("{}{block}{}", &text[..start], &text[end..])));
    }
    // `/\nexit 0\s*$/`: the first `\nexit 0` that only white space follows.
    let exit = text
        .match_indices("\nexit 0")
        .map(|(i, _)| i)
        .find(|i| text[i + 7..].chars().all(js::is_space));
    if let Some(i) = exit {
        return Ok(Some(format!("{}\n{block}{}", &text[..i], &text[i..])));
    }
    upsert_block(&text, &body, BlockStyle::Hash).map(Some)
}

pub struct Commands {
    pub session: String,
    pub guard: String,
    pub stop: String,
    pub prompt: String,
    pub statusline: String,
}

pub struct EditedSettings {
    pub text: String,
    pub undo: Vec<UndoOp>,
    pub script_path: Option<String>,
    pub needs_pipe: bool,
}

pub fn edit_settings(
    old: Option<&str>,
    cmds: &Commands,
    home: &str,
    automatic: bool,
) -> Result<EditedSettings, CoreError> {
    let original = match old {
        Some(text) if !js::trim(text).is_empty() => parse_jsonc(text)?,
        _ => Map::new(),
    };
    let (doc, removed): (_, Vec<RemovedHook>) =
        remove_hooks(&original, HookFormat::Claude, &|command| {
            !automatic && command.contains("/.claude/scripts/budget/")
        })?;
    let specs = vec![
        HookSpec {
            event: "SessionStart".into(),
            command: cmds.session.clone(),
            timeout: Some(15),
            status_message: Some("Checking subscription budgets".into()),
            ..HookSpec::default()
        },
        HookSpec {
            event: "PreToolUse".into(),
            matcher: Some("Agent|Task|Bash".into()),
            command: cmds.guard.clone(),
            timeout: Some(15),
            ..HookSpec::default()
        },
        HookSpec {
            event: "Stop".into(),
            command: cmds.stop.clone(),
            timeout: Some(10),
            ..HookSpec::default()
        },
        HookSpec {
            event: "UserPromptSubmit".into(),
            command: cmds.prompt.clone(),
            timeout: Some(10),
            ..HookSpec::default()
        },
    ];
    let mut next = upsert_hooks(&doc, HookFormat::Claude, &specs, "claude-code")?;
    let created = !next.contains_key("statusLine");
    let (mut script_path, mut needs_pipe) = (None, false);
    if created {
        next.insert(
            "statusLine".into(),
            json!({"type": "command", "command": cmds.statusline}),
        );
    } else {
        let command = next
            .get("statusLine")
            .and_then(|s| s.get("command"))
            .and_then(Value::as_str)
            .map(str::to_string);
        match command {
            Some(c) if js::is_pacer_statusline(&c) => {
                if let Some(line) = next.get_mut("statusLine").and_then(Value::as_object_mut) {
                    line.insert("command".into(), json!(cmds.statusline));
                }
            }
            Some(c) => {
                script_path = resolve_script(&c, home);
                needs_pipe = script_path.is_none();
            }
            None => needs_pipe = true,
        }
    }
    let same =
        old.is_some() && serde_json::to_string(&original).ok() == serde_json::to_string(&next).ok();
    let text = match old {
        Some(text) if same => text.to_string(),
        _ => render_doc(&next)?,
    };
    let mut undo = vec![UndoOp::Hooks {
        format: HookFormat::Claude,
        commands: vec![
            cmds.session.clone(),
            cmds.guard.clone(),
            cmds.stop.clone(),
            cmds.prompt.clone(),
        ],
        restore: removed,
    }];
    if created {
        undo.push(UndoOp::JsonKey {
            key: "statusLine".into(),
        });
    }
    Ok(EditedSettings {
        text,
        undo,
        script_path,
        needs_pipe,
    })
}

/// Remove pacer's MCP server through the CLI, saying what happened in `notes`. `true` when the
/// CLI exited 0.
fn remove_mcp(
    run: &mut dyn FnMut(&[String]) -> Result<CmdResult, String>,
    notes: &mut Vec<String>,
    argv: &[String],
) -> bool {
    let probe = [argv[0].clone(), "mcp".into(), "get".into(), "pacer".into()];
    let registered = run(&probe).is_ok_and(|r| r.code == 0);
    match run(argv) {
        Ok(result) => {
            if !registered {
                notes.push("MCP server pacer was not registered".into());
            }
            if result.code != 0 && registered {
                let text = if result.stderr.is_empty() {
                    &result.stdout
                } else {
                    &result.stderr
                };
                let first = text
                    .split('\n')
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches('\r');
                notes.push(format!(
                    "`{}` failed (exit {}): {first}",
                    shell_command(argv),
                    result.code
                ));
            } else if result.code == 0 && registered {
                notes.push(format!(
                    "removed MCP server pacer ({})",
                    shell_command(argv)
                ));
            }
            result.code == 0
        }
        Err(e) => {
            notes.push(format!("`{}` failed: {e}", shell_command(argv)));
            false
        }
    }
}

/// Undo of a recorded `claude mcp remove`: probe, remove, and say so.
pub fn undo_command(
    argv: &[String],
    env: &std::collections::BTreeMap<String, String>,
    runner: &dyn CommandRunner,
    notes: &mut Vec<String>,
) -> Option<bool> {
    (argv.get(1).map(String::as_str) == Some("mcp")
        && argv.get(2).map(String::as_str) == Some("remove"))
    .then(|| remove_mcp(&mut |a: &[String]| runner.run(a, env), notes, argv))
}

fn remove_argv(claude: &str) -> Vec<String> {
    ["mcp", "remove", "-s", "user", "pacer"]
        .iter()
        .map(|s| s.to_string())
        .fold(vec![claude.to_string()], |mut v, s| {
            v.push(s);
            v
        })
}

pub fn root(env: &PlanEnv) -> String {
    env.folder
        .clone()
        .unwrap_or_else(|| skill::join(&env.home, &[".claude"]))
}

pub fn plan(plan: &mut Plan) -> Result<(), CoreError> {
    let argv = plan.env.pacer_argv.clone();
    let command = shell_command(&argv);
    let mcp_on = plan.env.mcp == Some(true);
    let claude = mcp::cli(plan);
    if let (Some(claude), true) = (&claude, mcp_on) {
        let remove = remove_argv(claude);
        plan.run(&remove, None, true, None)?;
        let mut add: Vec<String> = ["mcp", "add", "-s", "user", "pacer", "--"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        add.insert(0, claude.clone());
        add.extend(argv.iter().cloned());
        add.push("mcp".into());
        let note = format!("registered MCP server pacer ({})", shell_command(&add));
        plan.run(&add, Some(&remove), false, Some(&note))?;
    } else if mcp_on {
        plan.notes.push(format!(
            "claude CLI not found: register the MCP server yourself with `claude mcp add -s user pacer -- {command} mcp`"
        ));
    }
    // ~/.claude.json is rewritten by running Claude sessions; let the claude CLI remove the entry.
    if plan.env.mcp == Some(false) && plan.env.mode != Mode::Reconcile {
        match &claude {
            Some(claude) => {
                let argv = remove_argv(claude);
                let mut notes = Vec::new();
                remove_mcp(
                    &mut |a: &[String]| plan.run_raw(a, None).map_err(|e| e.message),
                    &mut notes,
                    &argv,
                );
                plan.notes.extend(notes);
            }
            None => plan.notes.push(
                "claude CLI not found: remove the MCP server yourself with `claude mcp remove -s user pacer`".into(),
            ),
        }
    }
    let folder = root(&plan.env);
    if plan.env.mode != Mode::Reconcile {
        for path in legacy_files(plan, &folder)? {
            if plan.read(&path)?.is_some() {
                plan.move_aside(&path)?;
            }
        }
    }
    skill::install_skill(plan, &folder)?;
    let rules = skill::join(&folder, &["rules/pacer.md"]);
    plan.edit(&rules, |_| Ok(policy_text("claude-code")), vec![], None)?;
    let settings_path = skill::join(&folder, &["settings.json"]);
    let home = plan.env.home.clone();
    let cmds = Commands {
        session: format!("{command} msg hook session --planner claude-code"),
        stop: format!("{command} msg hook stop --planner claude-code"),
        prompt: format!("{command} msg hook prompt --planner claude-code"),
        guard: format!("{command} guard --planner claude-code"),
        statusline: format!("{command} statusline"),
    };
    let old = plan.read(&settings_path)?;
    let settings = edit_settings(
        old.as_deref(),
        &cmds,
        &home,
        plan.env.mode == Mode::Reconcile,
    )
    .map_err(|e| conflict(format!("cannot update {settings_path}: {}", e.message)))?;
    let text = settings.text.clone();
    plan.edit(&settings_path, |_| Ok(text), settings.undo.clone(), None)?;
    let mut needs_pipe = settings.needs_pipe;
    if let Some(script) = &settings.script_path
        && (plan.env.mode != Mode::Reconcile || plan.record.files.iter().any(|f| &f.path == script))
    {
        // The one script outside the account folder that is admitted; any other outside path is
        // refused by the read below, as the host refused it.
        if selected_source(&home, plan.pacer_home(), &folder, script).is_some() {
            plan.allow_source(script);
        }
        let next = match plan.read(script)? {
            Some(old) => edit_statusline_script(&old, &command)?.map(|n| (old, n)),
            None => None,
        };
        match next {
            None => needs_pipe = true,
            Some((old, next)) => {
                let undo = statusline_undo(&old);
                plan.edit(script, |_| Ok(next), vec![undo], None)?;
            }
        }
    }
    if needs_pipe {
        plan.notes.push(format!(
            "Pipe your status-line JSON to `{command} statusline` to include pacer budgets."
        ));
    }
    Ok(())
}

/// Entries of the data home that are never installation sources.
const PACER_PRIVATE: [&str; 23] = [
    "secrets",
    "state",
    "cache",
    "logs",
    "plugins",
    "install-locks",
    "locks",
    "endpoints",
    "ssh",
    "link",
    "orca",
    "orca-plugin",
    "worktrees",
    "runs",
    "token",
    "strategy.yaml",
    "activity.lock",
    "activity.json",
    "orca.json",
    "plugin-version.json",
    "plugin-live.json",
    "install-manifest.json",
    "install-transaction.json",
];

/// `plannerPrivatePath`: credential stores and pacer's own state are never installation sources.
pub fn private_path(home: &str, pacer_home: &Path, path: &Path) -> bool {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let fold = |p: &Path| p.to_string_lossy().to_lowercase();
    let home_path = Path::new(home);
    // The path is an ancestor of the home folder.
    let ancestor = |p: &Path| home_path.starts_with(p);
    if ancestor(path) || ancestor(&canonical) {
        return true;
    }
    if path == pacer_home {
        return true;
    }
    if let Ok(rel) = path.strip_prefix(pacer_home)
        && let Some(first) = rel.components().next()
        && PACER_PRIVATE.contains(&first.as_os_str().to_string_lossy().as_ref())
    {
        return true;
    }
    const TREES: [&str; 14] = [
        ".ssh",
        ".gnupg",
        ".aws",
        ".azure",
        ".kube",
        ".docker",
        ".config/gcloud",
        ".config/gh",
        ".config/arkcli",
        ".ark",
        ".local/share/keyrings",
        "Library/Keychains",
        "Library/Application Support/Cursor/User/globalStorage",
        ".config/Cursor/User/globalStorage",
    ];
    // By file identity too, so an alias of the data home, its private entries or a credential
    // tree (the macOS data-volume path, a symlinked directory) is private as well.
    let alias =
        |root: std::path::PathBuf| pacer_agent_connect::ops::inside_by_identity(path, &root);
    if pacer_agent_connect::ops::same_file(path, pacer_home)
        || PACER_PRIVATE.iter().any(|n| alias(pacer_home.join(n)))
        || TREES.iter().any(|t| alias(home_path.join(t)))
    {
        return true;
    }
    for tree in TREES {
        let root = fold(&home_path.join(tree));
        let inside = |p: &Path| {
            let p = fold(p);
            p == root || p.starts_with(&format!("{root}/"))
        };
        if inside(path) || inside(&canonical) {
            return true;
        }
    }
    credential_name(&path.to_string_lossy())
}

/// The credential file names `plannerPrivatePath` refuses, matched on any path segment.
fn credential_name(path: &str) -> bool {
    path.split('/').any(|seg| {
        let s = seg.to_lowercase();
        s.starts_with("credential")
            || matches!(
                s.as_str(),
                "auth.json"
                    | "authinfo"
                    | "cli-config.json"
                    | ".credentials.json"
                    | ".claude.json"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".git-credentials"
                    | "state.vscdb"
                    | "storage.json"
            )
            || s == ".env"
            || s.starts_with(".env.")
            || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"]
                .iter()
                .any(|k| s == *k || s == format!("{k}.pub"))
    })
}

/// The one script outside the account folder that a connect may edit (`plannerSelectedSources`):
/// an absolute path that is not private, inside the folder or an executable/`.sh` file outside the
/// other agents' folders, a regular file with one link and no symbolic link.
pub fn selected_source(
    home: &str,
    pacer_home: &Path,
    folder: &str,
    script: &str,
) -> Option<String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let path = Path::new(script);
    if !path.is_absolute() || private_path(home, pacer_home, path) {
        return None;
    }
    let selected = Path::new(folder);
    let inside = path == selected || path.starts_with(selected);
    let home_path = Path::new(home);
    let native = [
        home_path.join(".codex"),
        home_path.join(".cursor"),
        home_path.join(".config/opencode"),
        home_path.join(".local/share/opencode"),
        pacer_home.join("accounts"),
    ];
    if !inside && native.iter().any(|r| path.starts_with(r)) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    let executable = meta.permissions().mode() & 0o111 != 0;
    let sh = path.extension().is_some_and(|e| e == "sh");
    if !inside && !executable && !sh {
        return None;
    }
    (meta.is_file() && !meta.file_type().is_symlink() && meta.nlink() == 1)
        .then(|| script.to_string())
}

/// The status line script the settings of `folder` name, when `selected_source` admits it.
pub fn statusline_source(home: &str, pacer_home: &Path, folder: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(folder).join("settings.json")).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    let command = doc.get("statusLine")?.get("command")?.as_str()?;
    if command.is_empty() || command.chars().any(|c| js::is_space(c) || c == '\0') {
        return None;
    }
    let path = resolve_script(command, home)?;
    selected_source(home, pacer_home, folder, &path)
}

/// What a preview says about the settings and the status line.
pub fn preview_detail(env: &PlanEnv, fs: &Fs, folder: &str) -> Result<String, CoreError> {
    let old = fs
        .read_text(&Path::new(folder).join("settings.json"))?
        .unwrap_or_default();
    let settings = if js::trim(&old).is_empty() {
        Map::new()
    } else {
        match parse_jsonc(&old) {
            Ok(s) => s,
            Err(_) => {
                return Ok(
                    "settings.json: cannot preview malformed settings; repair it before connecting"
                        .into(),
                );
            }
        }
    };
    let Some(line) = settings.get("statusLine") else {
        return Ok("settings.json: SessionStart + PreToolUse hooks, and the status line (pacer statusline) because none is set".into());
    };
    let command = line.get("command").and_then(Value::as_str);
    if command.is_some_and(js::is_pacer_statusline) {
        return Ok("settings.json: SessionStart + PreToolUse hooks; refresh the existing pacer status line".into());
    }
    let script = command.and_then(|c| resolve_script(c, &env.home));
    let pipes = match script {
        Some(path) => {
            if selected_source(&env.home, fs.pacer_home(), folder, &path).is_some() {
                fs.allow_file(Path::new(&path));
            }
            let text = fs.read_text(Path::new(&path))?.unwrap_or_default();
            edit_statusline_script(&text, "pacer")?.is_some()
        }
        None => false,
    };
    Ok(if pipes {
        "settings.json: SessionStart + PreToolUse hooks; existing status line will be left alone. Its script will also pipe the input JSON to pacer statusline."
    } else {
        "settings.json: SessionStart + PreToolUse hooks; existing status line will be left alone. Pipe its input JSON to pacer statusline to include pacer budgets."
    }
    .into())
}

pub fn preview(env: &PlanEnv, fs: &Fs) -> Result<PreviewFiles, CoreError> {
    let folder = root(env);
    let skill_dir = env.skill_folder.clone().unwrap_or_else(|| folder.clone());
    let texts = skill::plugin_skill_texts(env, &skill_dir);
    let mut files = vec![skill::pacer_skill_path(&skill_dir)];
    files.extend(texts.iter().map(|(p, _)| p.clone()));
    files.push(skill::join(&folder, &["rules/pacer.md"]));
    files.push(skill::join(&folder, &["settings.json"]));
    Ok(PreviewFiles {
        files,
        kept: vec![skill::join(&folder, &["CLAUDE.md"])],
        skill_texts: texts.into_iter().collect(),
        detail: Some(json!(preview_detail(env, fs, &folder)?)),
        ..PreviewFiles::default()
    })
}
