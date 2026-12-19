//! The planners of installed planner plugins (A14): a `Planner` over a [`ProviderLane`], so the
//! connect engine commits what an outside plugin prepared exactly as it commits a compiled-in
//! planner's. As `installViaPlugin` of `src/install/index.ts`, `plannerPreview`, `reconcile.ts`
//! and `uninstall.ts`.
use crate::lease::{
    self as external, Bare, Expected, Lease, Provider, ProviderLane, Purpose, READ_DEADLINE,
    Request, WRITE_DEADLINE,
};
use pacer_agent_connect::{
    engine::{
        Planner, PreviewChange, PreviewFiles, UninstallInput, UninstallPlan, UninstallReport,
    },
    fsio::Fs,
    journal::PendingFile,
    ops::{PlannerSource, Targets},
    plan::{NoCommands, Plan, PlanEnv, PlanSkill},
    record::{Manifest, PlannerRecord},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_planners::claude;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The installed providers as a source of planners.
pub struct Providers {
    pub ctx: Ctx,
    pub lane: Arc<dyn ProviderLane>,
    pub targets: Arc<dyn Targets>,
}

impl PlannerSource for Providers {
    fn find(&self, agent: &str) -> Option<Arc<dyn Planner>> {
        // A provider the lane cannot read is no provider (TypeScript's `find` returns null).
        self.lane.provider(agent).ok().flatten()?;
        Some(Arc::new(External {
            agent: agent.to_owned(),
            ctx: self.ctx.clone(),
            lane: Arc::clone(&self.lane),
            targets: Arc::clone(&self.targets),
        }))
    }
}

pub struct External {
    agent: String,
    ctx: Ctx,
    lane: Arc<dyn ProviderLane>,
    targets: Arc<dyn Targets>,
}

fn unavailable(message: &str) -> CoreError {
    CoreError::new(Code::PluginUnavailable, message)
}

fn denied(message: &str) -> CoreError {
    CoreError::new(Code::CapabilityDenied, message)
}

fn skills_json(skills: &[PlanSkill]) -> Value {
    Value::Array(
        skills
            .iter()
            .map(|s| {
                json!({
                    "plugin": s.plugin, "name": s.name, "installedName": s.installed_name,
                    "description": s.description, "body": s.body,
                })
            })
            .collect(),
    )
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn identity_of(path: &str) -> Option<(String, external::Identity)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((
        path.to_owned(),
        (
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.mtime(),
            meta.mode(),
        ),
    ))
}

impl External {
    fn provider(&self) -> Result<Provider, CoreError> {
        self.lane
            .provider(&self.agent)?
            .ok_or_else(|| unavailable("selected planner plugin is unavailable"))
    }

    fn private(&self) -> impl Fn(&Path) -> bool + '_ {
        move |path| self.targets.private(&self.ctx, path)
    }

    /// The one script the agent's status line names, when the planner's settings name one
    /// (`plannerSelectedSources`).
    fn selected_files(&self, folder: &str) -> Vec<PathBuf> {
        if self.agent != "claude-code" {
            return vec![];
        }
        claude::statusline_source(
            &self.ctx.home.to_string_lossy(),
            &self.ctx.pacer_home,
            folder,
        )
        .map(PathBuf::from)
        .into_iter()
        .collect()
    }

    fn roots(&self, folder: &str, skill_folder: Option<&str>) -> Vec<PathBuf> {
        std::iter::once(folder)
            .chain(skill_folder)
            .map(PathBuf::from)
            .collect()
    }

    fn command_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        external::planner_environment(env)
    }
}

impl Planner for External {
    fn agent(&self) -> &str {
        &self.agent
    }

    fn command_binaries(&self) -> Vec<String> {
        if self.agent == "claude-code" {
            vec!["claude".into()]
        } else {
            vec![]
        }
    }

    fn config_variable(&self) -> Option<&str> {
        match self.agent.as_str() {
            "claude-code" => Some("CLAUDE_CONFIG_DIR"),
            "codex" => Some("CODEX_HOME"),
            _ => None,
        }
    }

    /// `withPlannerInstall`: the provider prepares, the host checks it against the lease and the
    /// captured identity, then the engine commits.
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        let provider = self.provider()?;
        let env = plan.env.clone();
        let purpose = if env.prepare_only {
            Purpose::Preview
        } else if env.mode == pacer_agent_connect::plan::Mode::Reconcile {
            Purpose::Reconcile
        } else {
            Purpose::Install
        };
        let folder = env.folder.clone().unwrap_or_default();
        let wants_command =
            purpose == Purpose::Install && self.agent == "claude-code" && env.mcp.is_some();
        if !provider.grants("fs.read") || !provider.grants("fs.write") {
            return Err(denied(
                "planner installation requires declared and granted file capabilities",
            ));
        }
        if wants_command && !provider.grants("process.spawn") {
            return Err(denied(
                "planner commands require declared and granted process capability",
            ));
        }
        let method = if purpose == Purpose::Preview {
            "planner.plan"
        } else {
            "planner.install"
        };
        if method == "planner.install"
            && !self
                .lane
                .features(&provider)?
                .iter()
                .any(|f| f == "plannerInstallTransactions")
        {
            return Err(denied("planner effects require negotiated transactions"));
        }
        let prior = plan.prior().cloned();
        let mut wire = json!({
            "now": env.now, "pacerArgv": env.pacer_argv, "plannerKey": env.planner_key,
        });
        let put = |wire: &mut Value, key: &str, value: Value| wire[key] = value;
        if let Some(mcp) = env.mcp {
            put(&mut wire, "mcp", json!(mcp));
        }
        if let Some(f) = &env.folder {
            put(&mut wire, "folder", json!(f));
        }
        if let Some(a) = &env.planner_account {
            put(&mut wire, "plannerAccount", json!(a));
        }
        if let Some(c) = &env.config_env {
            put(&mut wire, "configEnv", json!(c));
        }
        if env.mode == pacer_agent_connect::plan::Mode::Reconcile {
            put(&mut wire, "mode", json!("reconcile"));
        }
        if let Some(s) = &env.skill_folder {
            put(&mut wire, "skillFolder", json!(s));
        }
        if let Some(skills) = &env.skills {
            put(&mut wire, "skills", skills_json(skills));
            if !env.skills_keep.is_empty() {
                put(&mut wire, "skillsKeep", json!(env.skills_keep));
            }
        }
        let mut params = json!({
            "agent": self.agent, "home": env.home,
            "pacerHome": plan.pacer_home().to_string_lossy(),
            "env": wire, "binary": env.binary.as_deref().filter(|_| wants_command),
        });
        if let Some(prior) = &prior {
            params["prior"] = prior_wire(prior);
        }
        let private = self.private();
        let lease = Lease {
            purpose,
            roots: self.roots(&folder, env.skill_folder.as_deref()),
            files: self.selected_files(&folder),
            private: &private,
            binaries: if wants_command {
                vec![(
                    "claude".to_owned(),
                    env.binary.as_deref().and_then(identity_of),
                )]
            } else {
                vec![]
            },
            pacer_argv: env.pacer_argv.clone(),
            env: Self::command_env(&plan.command_environment()),
            account_home: env.folder.clone(),
            probe: None,
        };
        let (reply, admitted) = external::call(
            &*self.lane,
            &provider,
            plan,
            Request {
                method,
                deadline: if purpose == Purpose::Preview {
                    READ_DEADLINE
                } else {
                    WRITE_DEADLINE
                },
                params,
                lease: &lease,
            },
        )?;
        let expected = Expected {
            planner: env.planner_key.clone(),
            installed_at: prior.as_ref().map_or(env.now, |p| p.installed_at),
            pacer_argv: env.pacer_argv.clone(),
            account: env
                .planner_account
                .clone()
                .or_else(|| prior.as_ref().and_then(|p| p.account.clone())),
            folder: env
                .folder
                .clone()
                .or_else(|| prior.as_ref().and_then(|p| p.folder.clone())),
            config_env: env
                .config_env
                .clone()
                .or_else(|| prior.as_ref().and_then(|p| p.config_env.clone())),
            mcp: if env.mcp.is_some() && env.mode != pacer_agent_connect::plan::Mode::Reconcile {
                env.mcp
            } else {
                prior.as_ref().and_then(|p| p.mcp)
            },
        };
        let checked = external::check(
            &*self.lane,
            &provider,
            plan,
            &lease,
            reply,
            prior.as_ref(),
            &expected,
            &admitted,
            &env.skills_keep,
            true,
        )?;
        plan.adopt(
            checked.record,
            checked.files,
            checked.touched,
            checked.notes,
        );
        Ok(())
    }

    /// `plannerPreview`: the plugin lists what a connect would change.
    fn preview_files(&self, env: &PlanEnv, fs: &Fs) -> Result<PreviewFiles, CoreError> {
        let provider = self.provider()?;
        let folder = env.folder.clone().unwrap_or_default();
        let prior = pacer_agent_connect::journal::manifest_path(fs.pacer_home());
        let prior = fs
            .read_text(&prior)?
            .and_then(|text| Manifest::parse(&text).ok())
            .and_then(|m| m.record(&env.planner_key).ok().flatten());
        let mut wire = json!({
            "now": env.now, "pacerArgv": ["pacer"], "plannerKey": env.planner_key,
            "folder": folder,
        });
        if let Some(s) = &env.skill_folder {
            wire["skillFolder"] = json!(s);
        }
        if let Some(skills) = &env.skills {
            wire["skills"] = skills_json(skills);
        }
        let mut params = json!({
            "agent": self.agent, "home": env.home,
            "pacerHome": fs.pacer_home().to_string_lossy(), "env": wire, "binary": null,
        });
        if let Some(prior) = &prior {
            params["prior"] = serde_json::to_value(prior).unwrap_or(Value::Null);
        }
        let private = self.private();
        let lease = Lease {
            purpose: Purpose::Preview,
            roots: self.roots(&folder, env.skill_folder.as_deref()),
            files: self.selected_files(&folder),
            private: &private,
            binaries: vec![],
            pacer_argv: vec![],
            env: BTreeMap::new(),
            account_home: Some(folder.clone()),
            probe: None,
        };
        let runner = NoCommands;
        let (reply, _) = external::call(
            &*self.lane,
            &provider,
            &mut Bare {
                fs: Some(fs),
                runner: &runner,
            },
            Request {
                method: "planner.preview",
                deadline: READ_DEADLINE,
                params,
                lease: &lease,
            },
        )?;
        let strings = |v: &Value| -> Option<Vec<String>> {
            v.as_array()?
                .iter()
                .map(|x| x.as_str().map(str::to_owned))
                .collect()
        };
        let files = strings(&reply["files"]).ok_or_else(|| {
            CoreError::new(Code::PluginRefused, "planner returned an invalid preview")
        })?;
        let verdict = |kind: &str| {
            ["create", "update", "restore", "unchanged", "kept"]
                .into_iter()
                .find(|k| *k == kind)
        };
        let changes = match reply["changes"].as_array() {
            None => None,
            Some(list) => Some(
                list.iter()
                    .map(|item| {
                        Some(PreviewChange {
                            path: item["path"].as_str()?.to_owned(),
                            change: verdict(item["change"].as_str()?)?,
                        })
                    })
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        CoreError::new(Code::PluginRefused, "planner returned an invalid preview")
                    })?,
            ),
        };
        Ok(PreviewFiles {
            files,
            changes,
            undo: reply["undo"].as_str().map(str::to_owned),
            detail: reply["detail"].as_str().map(|d| json!(d)),
            ..PreviewFiles::default()
        })
    }

    /// `uninstallPlanner` through the plugin: it reverts the recorded files and runs the
    /// recorded command undos itself, through the host.
    fn prepare_uninstall(
        &self,
        input: &UninstallInput<'_>,
    ) -> Option<Result<UninstallPlan, CoreError>> {
        let provider = self.lane.provider(&self.agent).ok().flatten()?;
        Some(self.uninstall(&provider, input))
    }
}

/// The record as the plugin is sent it: never its undo snapshot.
fn prior_wire(prior: &PlannerRecord) -> Value {
    let mut value = serde_json::to_value(prior).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.remove("undoConnect");
    }
    value
}

impl External {
    fn uninstall(
        &self,
        provider: &Provider,
        input: &UninstallInput<'_>,
    ) -> Result<UninstallPlan, CoreError> {
        let prior = input.prior;
        let folder = prior.folder.clone().unwrap_or_else(|| {
            pacer_agent_connect::ops::default_folder(&self.ctx, &self.agent)
                .to_string_lossy()
                .into_owned()
        });
        let wants_command = self.agent == "claude-code" && !prior.commands.is_empty();
        if !provider.grants("fs.read") || !provider.grants("fs.write") {
            return Err(denied(
                "planner installation requires declared and granted file capabilities",
            ));
        }
        if wants_command && !provider.grants("process.spawn") {
            return Err(denied(
                "planner commands require declared and granted process capability",
            ));
        }
        if !self
            .lane
            .features(provider)?
            .iter()
            .any(|f| f == "plannerInstallTransactions")
        {
            return Err(denied("planner effects require negotiated transactions"));
        }
        let binary = wants_command
            .then(|| pacer_agent_connect::engine::which("claude", input.search_path))
            .flatten();
        let mut wire = json!({
            "now": now(), "pacerArgv": prior.pacer_argv, "plannerKey": input.key,
            "folder": folder,
        });
        if let Some(a) = &prior.account {
            wire["plannerAccount"] = json!(a);
        }
        if let Some(c) = &prior.config_env {
            wire["configEnv"] = json!(c);
        }
        let params = json!({
            "agent": self.agent, "home": input.home,
            "pacerHome": input.fs.pacer_home().to_string_lossy(),
            "env": wire, "binary": binary, "prior": prior_wire(prior),
        });
        let private = self.private();
        let mut env_in: BTreeMap<String, String> = BTreeMap::new();
        env_in.insert("PATH".into(), input.search_path.to_owned());
        env_in.insert("HOME".into(), input.home.to_owned());
        env_in.extend(prior.config_env.clone().unwrap_or_default());
        let lease = Lease {
            purpose: Purpose::Uninstall,
            roots: vec![PathBuf::from(&folder)],
            files: prior
                .files
                .iter()
                .flat_map(|f| std::iter::once(&f.path).chain(f.backup.as_ref()))
                .map(PathBuf::from)
                .collect(),
            private: &private,
            binaries: if wants_command {
                vec![("claude".to_owned(), binary.as_deref().and_then(identity_of))]
            } else {
                vec![]
            },
            pacer_argv: prior.pacer_argv.clone(),
            env: Self::command_env(&env_in),
            account_home: Some(folder.clone()),
            probe: None,
        };
        let mut io = Bare {
            fs: Some(input.fs),
            runner: input.runner,
        };
        let (reply, admitted) = external::call(
            &*self.lane,
            provider,
            &mut io,
            Request {
                method: "planner.uninstall",
                deadline: WRITE_DEADLINE,
                params,
                lease: &lease,
            },
        )?;
        let expected = Expected {
            planner: input.key.to_owned(),
            installed_at: prior.installed_at,
            pacer_argv: prior.pacer_argv.clone(),
            account: prior.account.clone(),
            folder: prior.folder.clone(),
            config_env: prior.config_env.clone(),
            mcp: prior.mcp,
        };
        let checked = external::check(
            &*self.lane,
            provider,
            &io,
            &lease,
            reply,
            Some(prior),
            &expected,
            &admitted,
            &[],
            false,
        )?;
        let (restored, removed, reverted, notes) = checked.report.unwrap_or_default();
        let files: Vec<PendingFile> = checked
            .files
            .into_iter()
            .filter(|f| f.before != f.after)
            .collect();
        Ok((
            files,
            UninstallReport {
                restored,
                removed,
                reverted,
                notes,
                incomplete: false,
            },
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// `planner.detect` and `planner.check`: the read-only methods of a provider.

/// The four agents of the picker, which `planner.detect` selects a provider for.
pub const DETECTED_AGENTS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];
/// `DETECT_DEADLINE_MS` of `src/install/detection.ts`.
const DETECT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

fn agent_name(agent: &str) -> &str {
    match agent {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        other => other,
    }
}

/// The plugin that probes every agent of the picker (`detectAgents` of `src/install/detection.ts`).
pub fn detection_provider(lane: &dyn ProviderLane) -> Result<Provider, CoreError> {
    lane.provider_for_all(&DETECTED_AGENTS)?
        .ok_or_else(|| unavailable("planner detection plugin unavailable"))
}

/// The version command of a found binary (never Cursor's), as TypeScript issues it.
pub fn detection_probe(binary: Option<(&str, &str)>) -> Option<Vec<String>> {
    let (name, path) = binary?;
    (name != "cursor").then(|| vec![path.to_owned(), "--version".to_owned()])
}

/// One agent's row from the provider: `planner.detect` with the binary the host found and the
/// one probe it admits.
pub fn detect_row(
    ctx: &Ctx,
    lane: &dyn ProviderLane,
    provider: &Provider,
    agent: &str,
    binary: Option<(&str, &str)>,
    runner: &dyn pacer_agent_connect::plan::CommandRunner,
) -> Result<Value, CoreError> {
    let probe = detection_probe(binary);
    let mut params = json!({
        "agent": agent,
        "binary": binary.map(|(name, path)| json!({"name": name, "path": path})),
    });
    if let Some(argv) = &probe {
        params["probe"] = json!({
            "argv": argv, "timeoutMs": 5000, "cwd": ctx.home.to_string_lossy(),
            "env": {"HOME": ctx.home.to_string_lossy(), "PATH": ctx.env.get("PATH").cloned().unwrap_or_default()},
        });
    }
    let private = |_: &Path| false;
    let lease = Lease {
        purpose: Purpose::Preview,
        roots: vec![],
        files: vec![],
        private: &private,
        binaries: vec![],
        pacer_argv: vec![],
        env: BTreeMap::new(),
        account_home: None,
        probe,
    };
    let result = external::call(
        lane,
        provider,
        &mut Bare { fs: None, runner },
        Request {
            method: "planner.detect",
            deadline: DETECT_DEADLINE,
            params,
            lease: &lease,
        },
    );
    match result {
        Ok((row, _)) => Ok(row),
        Err(e) if e.code == Code::PluginTimeout => Err(CoreError::new(
            Code::PluginTimeout,
            format!("Detecting {} timed out", agent_name(agent)),
        )),
        Err(e) => Err(e),
    }
}

/// The folder a check reads under and the exact files beside it (`plannerCheck` before it calls).
fn check_scope(
    ctx: &Ctx,
    agent: &str,
    record: &PlannerRecord,
    selected_folder: Option<&str>,
) -> (String, Vec<PathBuf>) {
    let folder = selected_folder
        .map(str::to_owned)
        .or_else(|| record.folder.clone())
        .unwrap_or_else(|| {
            let sub = match agent {
                "claude-code" => ".claude".to_owned(),
                "opencode" => ".config/opencode".to_owned(),
                other => format!(".{other}"),
            };
            ctx.home.join(sub).to_string_lossy().into_owned()
        });
    let selected: Vec<PathBuf> = if agent == "claude-code" {
        claude::statusline_source(&ctx.home.to_string_lossy(), &ctx.pacer_home, &folder)
            .map(PathBuf::from)
            .into_iter()
            .collect()
    } else {
        vec![]
    };
    // A legacy default Codex record may keep only its skill in `CODEX_HOME`: that exact file.
    let legacy = record
        .files
        .iter()
        .filter(|f| f.path.ends_with("/skills/pacer/SKILL.md"))
        .map(|f| PathBuf::from(&f.path));
    let files = selected.into_iter().chain(legacy).collect();
    (folder, files)
}

fn check_paths(record: &PlannerRecord) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for file in &record.files {
        paths.push(file.path.clone());
        paths.extend(file.backup.clone());
    }
    paths.sort();
    paths.dedup();
    paths
}

/// Whether a check may read the record's files at all: they must lie under the record's folder
/// (or be one of the exact files beside it). The same refusal whichever planner then reads them.
pub fn check_policy(
    ctx: &Ctx,
    targets: &dyn Targets,
    key: &str,
    record: &PlannerRecord,
    selected_folder: Option<&str>,
) -> Result<(), CoreError> {
    let agent = key.split('#').next().unwrap_or(key);
    let (folder, files) = check_scope(ctx, agent, record, selected_folder);
    let private = |path: &Path| targets.private(ctx, path);
    let policy = Lease {
        purpose: Purpose::Preview,
        roots: vec![PathBuf::from(&folder)],
        files,
        private: &private,
        binaries: vec![],
        pacer_argv: vec![],
        env: BTreeMap::new(),
        account_home: Some(folder),
        probe: None,
    };
    if check_paths(record).iter().any(|p| !policy.permits(p)) {
        return Err(denied("planner check path outside selected file policy"));
    }
    Ok(())
}

/// The canonical bundle's own check of a record's files, under the same path policy.
pub fn check_bundle(
    ctx: &Ctx,
    registry: &pacer_agent_connect::ops::Registry,
    key: &str,
    record: &PlannerRecord,
) -> Result<bool, CoreError> {
    check_policy(
        ctx,
        registry.targets(),
        key,
        record,
        record.folder.as_deref(),
    )?;
    let fs = pacer_agent_connect::ops::fs_for(ctx, registry.targets())?;
    Ok(pacer_planners::check::check(&fs, record)?.intact)
}

/// `plannerCheck` (`src/plugins/planner-check.ts`): the plugin reports whether a record's files
/// are intact. It may read only those files and their backups.
pub fn check_record(
    ctx: &Ctx,
    lane: &dyn ProviderLane,
    targets: &dyn Targets,
    fs: &Fs,
    key: &str,
    record: &PlannerRecord,
    selected_folder: Option<&str>,
) -> Result<Value, CoreError> {
    let agent = key.split('#').next().unwrap_or(key);
    let provider = lane
        .provider(agent)?
        .ok_or_else(|| unavailable("planner check plugin unavailable"))?;
    check_policy(ctx, targets, key, record, selected_folder)?;
    let (folder, _) = check_scope(ctx, agent, record, selected_folder);
    let private = |path: &Path| targets.private(ctx, path);
    // The plugin reads exactly these paths and nothing beside them.
    let lease = Lease {
        purpose: Purpose::Preview,
        roots: vec![],
        files: check_paths(record).iter().map(PathBuf::from).collect(),
        private: &private,
        binaries: vec![],
        pacer_argv: vec![],
        env: BTreeMap::new(),
        account_home: Some(folder),
        probe: None,
    };
    let runner = NoCommands;
    let params = json!({
        "agent": agent,
        "files": serde_json::to_value(&record.files).unwrap_or(Value::Null),
    });
    let (reply, _) = external::call(
        lane,
        &provider,
        &mut Bare {
            fs: Some(fs),
            runner: &runner,
        },
        Request {
            method: "planner.check",
            deadline: READ_DEADLINE,
            params,
            lease: &lease,
        },
    )?;
    Ok(reply)
}
