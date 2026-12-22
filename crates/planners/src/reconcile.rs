//! `pacer integrations refresh`: bring every recorded integration up to date with this build's
//! assets, never touching what the person changed (`src/install/reconcile.ts`,
//! `reconcile-target.ts`). A conflict is a result row, not a failure of the whole run.
use crate::target::allowed_pair;
use pacer_agent_connect::{
    engine::Engine,
    fsio::Fs,
    fsx::{sha256_hex, shell_command},
    jsonc::get_member,
    managed::managed_content,
    ops::{Registry, Target, default_folder, engine, pacer_argv, plan_env},
    plan::Mode,
    record::{FileChange, Manifest, PlannerRecord},
    undo::UndoOp,
};
use pacer_config::model::Strategy;
use pacer_foundation::{Ctx, api::CoreError};
use pacer_js_json::{js_semantics::locale_compare, stringify};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

const AGENTS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];

/// One row of the refresh report.
#[derive(Debug, Clone, PartialEq)]
pub struct IntegrationResult {
    pub target: String,
    /// `current`, `refreshed`, `conflict` or `failed`.
    pub state: &'static str,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub notes: Vec<String>,
    pub code: Option<String>,
}

impl IntegrationResult {
    pub fn to_json(&self) -> Value {
        let mut row = json!({"target": self.target, "state": self.state});
        if let Some(d) = &self.detail {
            row["detail"] = json!(d);
        }
        if let Some(h) = &self.hint {
            row["hint"] = json!(h);
        }
        if !self.notes.is_empty() {
            row["notes"] = json!(self.notes);
        }
        if let Some(c) = &self.code {
            row["code"] = json!(c);
        }
        row
    }

    pub fn is_unresolved(&self) -> bool {
        matches!(self.state, "conflict" | "failed")
    }
}

fn error_result(target: &str, message: String, code: Option<String>) -> IntegrationResult {
    IntegrationResult {
        target: target.to_string(),
        state: "conflict",
        detail: Some(message),
        hint: Some(format!(
            "Preserve your customizations, then reconnect the intended integration with pacer install {target}"
        )),
        notes: vec![],
        code,
    }
}

fn from_error(target: &str, e: &CoreError) -> IntegrationResult {
    let code = serde_json::to_value(e.code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    error_result(target, e.message.clone(), code)
}

/// The agent of a record key, `None` for a key that is not one of the four agents'.
pub fn recorded_agent(key: &str) -> Option<&'static str> {
    let agent = key.split('#').next().unwrap_or_default();
    AGENTS.iter().copied().find(|a| *a == agent)
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn plain(message: &str) -> CoreError {
    CoreError::new(pacer_foundation::api::Code::Conflict, message)
}

/// The target a record names (`resolveRecordedTarget`), refusing an identity that changed.
fn recorded_target(ctx: &Ctx, key: &str, record: &PlannerRecord) -> Result<Target, CoreError> {
    let agent = recorded_agent(key).filter(|_| record.planner == key && !key.contains('@'));
    let Some(agent) = agent else {
        return Err(plain("invalid recorded integration identity"));
    };
    let from_key = key.split_once('#').map(|(_, a)| a);
    let account = record.account.as_deref().or(from_key);
    if key.contains('#') && from_key != account {
        return Err(plain("recorded account identity changed"));
    }
    let default_root = default_folder(ctx, agent);
    let suffix = if agent == "claude-code" {
        "/rules/pacer.md"
    } else {
        "/AGENTS.md"
    };
    let file = |end: &str| record.files.iter().find(|f| f.path.ends_with(end));
    let inferred = file(suffix)
        .map(|f| f.path[..f.path.len() - suffix.len()].to_string())
        .or_else(|| {
            file("/hooks.json").and_then(|f| {
                Path::new(&f.path)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
            })
        });
    let folder = lexical(Path::new(
        record
            .folder
            .as_deref()
            .or(inferred.as_deref())
            .unwrap_or(&text(&default_root)),
    ));
    if let Some(name) = account {
        let strategy = Strategy::load(&ctx.pacer_home).ok();
        let entry = strategy
            .as_ref()
            .and_then(|s| s.value().get("accounts"))
            .and_then(|a| a.get(name));
        let kind = entry
            .and_then(|a| a.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(entry) = entry.filter(|_| allowed_pair(agent, kind)) else {
            return Err(plain(
                "recorded account no longer exists or has changed agent type",
            ));
        };
        let current = pacer_account_ops::account_folder(ctx, entry).or_else(|| {
            (entry.get("source").and_then(Value::as_str) == Some("default"))
                .then(|| default_root.clone())
        });
        if current.is_none_or(|c| lexical(&c) != folder) {
            return Err(plain(
                "recorded account folder changed; reconnect the intended account",
            ));
        }
    } else if inferred.is_none() && record.folder.is_none() {
        return Err(plain(
            "recorded integration folder cannot be established; reconnect the intended account",
        ));
    }
    let variable = match agent {
        "codex" => Some("CODEX_HOME"),
        "claude-code" => Some("CLAUDE_CONFIG_DIR"),
        _ => None,
    };
    let skill_root = file("/skills/pacer/SKILL.md")
        .map(|f| PathBuf::from(&f.path[..f.path.len() - "/skills/pacer/SKILL.md".len()]))
        .unwrap_or_else(|| folder.clone());
    if let Some(config) = &record.config_env
        && config.iter().any(|(name, value)| {
            Some(name.as_str()) != variable || lexical(Path::new(value)) != folder
        })
    {
        return Err(plain(
            "recorded integration environment conflicts with account identity",
        ));
    }
    Ok(Target {
        folder,
        skill_folder: Some(skill_root),
        key: key.to_string(),
        account: account.map(str::to_string),
        config_env: record.config_env.clone(),
    })
}

/// A legacy record has no explicit MCP choice: infer it only from a recorded owned file, never
/// by claiming a registration the person made.
fn recorded_mcp(fs: &Fs, agent: &str, record: &PlannerRecord) -> bool {
    if agent == "claude-code" {
        return false;
    }
    if let Some(mcp) = record.mcp {
        return mcp;
    }
    for file in &record.files {
        let owned = file
            .undo
            .iter()
            .any(|op| matches!(op, UndoOp::TomlTable { .. } | UndoOp::JsonMember { .. }));
        if !owned {
            continue;
        }
        let Ok(Some(body)) = fs.read_text(Path::new(&file.path)) else {
            continue;
        };
        return match agent {
            "codex" => body
                .parse::<toml::Table>()
                .is_ok_and(|t| t.get("mcp_servers").and_then(|m| m.get("pacer")).is_some()),
            "cursor" => {
                get_member(&body, &["mcpServers".into(), "pacer".into()]).is_ok_and(|v| v.is_some())
            }
            _ => get_member(&body, &["mcp".into(), "pacer".into()]).is_ok_and(|v| v.is_some()),
        };
    }
    false
}

fn managed_text(text: &str, undo: &[UndoOp]) -> Option<String> {
    managed_content(text, undo).ok()
}

/// Whether the content a file has now is still what pacer wrote or manages.
fn managed_intact(old: &FileChange, current: &str) -> bool {
    old.managed.as_ref().is_some_and(|m| {
        managed_text(current, &old.undo).is_some_and(|c| sha256_hex(c.as_bytes()) == m.hash)
    })
}

fn changed(path: &str) -> CoreError {
    plain(&format!("managed integration content changed: {path}"))
}

/// What must hold before a refresh writes: no other record owns a path, no file pacer manages was
/// changed by the person, and the fingerprint of what the refresh would write.
fn check_plan(
    fs: &Fs,
    manifest: &Manifest,
    key: &str,
    prior: &PlannerRecord,
    pacer_argv: &[String],
    plan: &mut pacer_agent_connect::plan::Prepared,
    target: &Target,
) -> Result<bool, CoreError> {
    let latest = manifest.record(key).ok().flatten().unwrap_or(prior.clone());
    for other_key in manifest.planners.keys() {
        if other_key == key || recorded_agent(other_key).is_none() {
            continue;
        }
        let Some(other) = manifest.record(other_key).ok().flatten() else {
            continue;
        };
        if latest
            .files
            .iter()
            .any(|f| other.files.iter().any(|o| o.path == f.path))
        {
            return Err(plain(&format!(
                "integration ownership overlaps {other_key}"
            )));
        }
    }
    for file in &plan.files {
        let old = latest.files.iter().find(|o| o.path == file.path);
        let Some(before) = &file.before else { continue };
        let Some(old) = old else {
            if file.after.as_ref() == Some(before) {
                continue;
            }
            return Err(plain(&format!(
                "unrecorded integration file would be replaced: {}",
                file.path
            )));
        };
        let intact = old.after_hash.as_deref() == Some(sha256_hex(before.as_bytes()).as_str());
        let managed = managed_intact(old, before);
        let owns_status_line = key.starts_with("claude-code")
            && old
                .undo
                .iter()
                .any(|op| matches!(op, UndoOp::JsonKey { key } if key == "statusLine"));
        let status_line_intact = !owns_status_line
            || get_member(before, &["statusLine".into(), "command".into()])
                .ok()
                .flatten()
                == Some(json!(format!(
                    "{} statusline",
                    shell_command(&latest.pacer_argv)
                )));
        let legacy_unchanged = old.managed.is_none()
            && !old.undo.is_empty()
            && file.after.as_ref().is_some_and(|after| {
                status_line_intact
                    && managed_text(before, &old.undo)
                        .is_some_and(|b| managed_text(after, &old.undo).is_some_and(|a| a == b))
            });
        if !intact
            && !managed
            && !legacy_unchanged
            && !(old.undo.is_empty() && file.after.as_ref() == Some(before))
        {
            return Err(changed(&file.path));
        }
    }
    for old in &latest.files {
        if old.action == "moved"
            || old.undo.is_empty()
            || plan.files.iter().any(|f| f.path == old.path)
            || !plan.record.files.iter().any(|f| f.path == old.path)
        {
            continue;
        }
        let Ok(Some(now)) = fs.read_text(Path::new(&old.path)) else {
            continue;
        };
        if old.after_hash.as_deref() != Some(sha256_hex(now.as_bytes()).as_str())
            && !managed_intact(old, &now)
        {
            return Err(changed(&old.path));
        }
    }
    let mut assets: Vec<(String, Value)> = plan
        .record
        .files
        .iter()
        .filter(|f| f.action != "moved")
        .map(|f| {
            let hash = f
                .managed
                .as_ref()
                .map(|m| &m.hash)
                .or(f.after_hash.as_ref());
            (f.path.clone(), hash.map_or(Value::Null, |h| json!(h)))
        })
        .collect();
    assets.sort_by(|a, b| locale_compare(&a.0, &b.0));
    let mut basis = json!({"schema": 1, "key": key, "folder": text(&target.folder)});
    if let Some(env) = &target.config_env {
        basis["configEnv"] = json!(env);
    }
    basis["argv"] = json!(pacer_argv);
    basis["assets"] = Value::Array(assets.iter().map(|(p, h)| json!([p, h])).collect());
    let fingerprint = sha256_hex(stringify(&basis).as_bytes());
    let moved = !plan.touched.is_empty()
        || latest
            .integration
            .as_ref()
            .and_then(|i| i.get("fingerprint"))
            .and_then(Value::as_str)
            != Some(fingerprint.as_str());
    plan.record.integration = Some(json!({"schema": 1, "fingerprint": fingerprint}));
    Ok(moved)
}

/// Reconciles one recorded integration. `prepare_only` reads and checks without writing.
fn assess(
    ctx: &Ctx,
    registry: &Registry,
    engine: &Engine,
    key: &str,
    prior: &PlannerRecord,
    prepare_only: bool,
) -> Result<IntegrationResult, CoreError> {
    let agent =
        recorded_agent(key).ok_or_else(|| plain("invalid recorded integration identity"))?;
    let planner = registry.find(agent).ok_or_else(|| {
        CoreError::new(
            pacer_foundation::api::Code::PluginUnavailable,
            format!("planner plugin unavailable: {agent}"),
        )
    })?;
    let target = recorded_target(ctx, key, prior)?;
    let mut env = plan_env(ctx, registry, &*planner, &target)?;
    env.binary = None;
    env.mode = Mode::Reconcile;
    env.mcp = recorded_mcp(&engine.fs, agent, prior).then_some(true);
    env.pacer_argv = pacer_argv(ctx)?;
    if agent == "codex" {
        env.process_env.insert(
            "CODEX_HOME".into(),
            env.skill_folder.clone().unwrap_or_default(),
        );
    }
    let mut state = "current";
    let argv = env.pacer_argv.clone();
    let outcome = engine.reconcile(&*planner, env, prepare_only, &mut |manifest, plan| {
        let moved = check_plan(&engine.fs, manifest, key, prior, &argv, plan, &target)?;
        state = if moved { "refreshed" } else { "current" };
        Ok(())
    })?;
    // Only what the installer said about a plugin's skill files stays in the result.
    let notes = outcome
        .notes
        .into_iter()
        .filter(|n| is_skill_note(n))
        .collect();
    Ok(IntegrationResult {
        target: key.to_string(),
        state,
        detail: None,
        hint: None,
        notes,
        code: None,
    })
}

/// `/\/skills\/(?!pacer\/)|plugin skill/i`.
fn is_skill_note(note: &str) -> bool {
    if note.to_lowercase().contains("plugin skill") {
        return true;
    }
    note.match_indices("/skills/")
        .any(|(i, m)| !note[i + m.len()..].starts_with("pacer/"))
}

fn run_target(ctx: &Ctx, registry: &Registry, key: &str, prepare_only: bool) -> IntegrationResult {
    let outcome = engine(ctx, registry).and_then(|engine| {
        let record = engine.record(key)?;
        match record {
            None => Ok(IntegrationResult {
                target: key.to_string(),
                state: "current",
                detail: None,
                hint: None,
                notes: vec![],
                code: None,
            }),
            Some(prior) => {
                let only = prepare_only || prior.undone_at.is_some();
                assess(ctx, registry, &engine, key, &prior, only)
            }
        }
    });
    outcome.unwrap_or_else(|e| from_error(key, &e))
}

/// Whether the record is still current for this build, read only (the doctor's freshness).
pub fn integration_freshness(ctx: &Ctx, registry: &Registry, target: &str) -> IntegrationResult {
    if recorded_agent(target).is_none() {
        return IntegrationResult {
            target: target.to_string(),
            state: "current",
            detail: None,
            hint: None,
            notes: vec![],
            code: None,
        };
    }
    run_target(ctx, registry, target, true)
}

/// Every recorded integration (or just `target`), one row each; a manifest that cannot be read
/// is an error for the whole run.
pub fn reconcile_integrations(
    ctx: &Ctx,
    registry: &Registry,
    target: Option<&str>,
) -> Result<Vec<IntegrationResult>, CoreError> {
    let manifest = engine(ctx, registry)?.manifest()?;
    Ok(manifest
        .planners
        .keys()
        .filter(|k| recorded_agent(k).is_some() && target.is_none_or(|t| t == k.as_str()))
        .map(|key| run_target(ctx, registry, key, false))
        .collect())
}

/// The rows of [`reconcile_integrations`] when no planner may be asked: every recorded integration
/// is a conflict with `error`, and nothing is read or written for it.
pub fn refuse_integrations(
    ctx: &Ctx,
    error: &CoreError,
) -> Result<Vec<IntegrationResult>, CoreError> {
    let manifest = engine(ctx, &crate::registry())?.manifest()?;
    Ok(manifest
        .planners
        .keys()
        .filter(|k| recorded_agent(k).is_some())
        // A strategy that cannot be read is no `CoreError` in TypeScript, so the row has no code.
        .map(|key| error_result(key, error.message.clone(), None))
        .collect())
}
