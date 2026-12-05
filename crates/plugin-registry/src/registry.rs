//! Plugin registry entries, refresh and snapshots (`src/plugins/registry.ts`).

#[cfg(test)]
mod tests;

use crate::{
    bundled::BundledRow,
    classifier, refusal, sibling,
    states::{enabled, wire},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{
    PluginGrant, PluginState, PluginsConfig, host_range_accepts, parse_manifest,
};
use pacer_plugin_ops::public::Entry;
use pacer_plugin_protocol::VERSION as PLUGIN_PROTOCOL_VERSION;
use pacer_plugin_runtime::crash::{self, CRASH_LIMIT, CRASH_WINDOW, MAX_BACKOFF};
use pacer_store::{append_activity, publish};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

const SURFACE_KINDS: &[&str] = &["activity", "panelTabs", "settings", "status"];

/// Where children come from: the pacer executable for `plugin run`, and sibling lookup.
#[derive(Clone, Debug)]
pub struct RegistryEnv {
    pub pacer_exe: PathBuf,
    pub explicit_sibling: Option<PathBuf>,
    pub sibling_dir: Option<PathBuf>,
    pub expected_version: String,
}

impl RegistryEnv {
    pub fn from_ctx(ctx: &Ctx) -> Self {
        let explicit = ctx
            .env
            .get("PACER_ASSISTANT_PACER_BIN")
            .filter(|p| !p.is_empty() && Path::new(p).exists())
            .map(PathBuf::from);
        let core_argv = ctx.env.get("PACER_CORE_ARGV").and_then(|raw| {
            serde_json::from_str::<Vec<String>>(raw)
                .ok()
                .and_then(|argv| argv.into_iter().next())
        });
        let pacer_exe = ctx
            .env
            .get("PACER_BIN")
            .map(String::as_str)
            .or(core_argv.as_deref())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("pacer-core"));
        let sibling_dir = pacer_exe.parent().map(Path::to_path_buf);
        Self {
            pacer_exe,
            explicit_sibling: explicit,
            sibling_dir,
            expected_version: package_version().into(),
        }
    }

    #[cfg(test)]
    pub fn for_tests(root: &Path) -> Self {
        Self {
            pacer_exe: root.join("pacer-core"),
            explicit_sibling: None,
            sibling_dir: Some(root.to_path_buf()),
            expected_version: package_version().into(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RegistryOptions {
    pub read_only: bool,
    pub publish_runtime_state: bool,
}

#[derive(Clone)]
pub(crate) struct InnerEntry {
    native_identity: Uuid,
    native_ui_revision: u64,
    native_surface_revisions: BTreeMap<String, u64>,
    pub(crate) manifest: Option<Value>,
    pub(crate) bundled: bool,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) state: PluginState,
    pub(crate) error: Option<String>,
    served: Vec<String>,
    plugin_protocol: Option<String>,
    crashes: Vec<u64>,
    pub(crate) next_start_at: u64,
    pub(crate) observation_fingerprint: Option<String>,
    planner_fingerprint: Option<String>,
    pub(crate) native_pid: Option<u32>,
}

pub struct PluginRegistry {
    bundled: Vec<BundledRow>,
    env: RegistryEnv,
    options: RegistryOptions,
    entries: Mutex<HashMap<String, InnerEntry>>,
    order: Mutex<Vec<String>>,
    refused_shadows: Mutex<HashSet<String>>,
}

impl PluginRegistry {
    pub fn new(bundled: Vec<BundledRow>, env: RegistryEnv) -> Self {
        Self::with_options(bundled, env, RegistryOptions::default())
    }

    pub fn with_options(
        bundled: Vec<BundledRow>,
        env: RegistryEnv,
        options: RegistryOptions,
    ) -> Self {
        Self {
            bundled,
            env,
            options,
            entries: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            refused_shadows: Mutex::new(HashSet::new()),
        }
    }

    fn note_id(&self, id: &str) {
        if let Ok(mut order) = self.order.lock()
            && !order.iter().any(|x| x == id)
        {
            order.push(id.to_owned());
        }
    }

    pub fn peek(&self, id: &str) -> Option<PluginState> {
        self.entries.lock().ok()?.get(id).map(|e| e.state)
    }

    pub fn set_pid(&self, id: &str, pid: Option<u32>) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(e) = entries.get_mut(id)
        {
            e.native_pid = pid;
        }
    }

    #[cfg(test)]
    pub(crate) fn next_start_at(&self, id: &str) -> Option<u64> {
        self.entries
            .lock()
            .ok()?
            .get(id)
            .and_then(|e| (e.next_start_at > 0).then_some(e.next_start_at))
    }

    pub fn refresh(&self, ctx: &Ctx) -> Result<(), CoreError> {
        let cfg = plugins_config(ctx)?;
        let mut seen = HashSet::<String>::new();
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        for row in &self.bundled {
            let fresh = !entries.contains_key(row.id);
            let manifest = if row.id == "pacer-classify" {
                classifier::manifest_for(ctx, row.manifest)?
            } else {
                serde_json::from_str(row.manifest).map_err(|e| internal(&e.to_string()))?
            };
            self.note_id(row.id);
            let entry = entries
                .entry(row.id.to_owned())
                .or_insert_with(|| new_entry(row.id));
            entry.manifest = Some(manifest);
            entry.bundled = true;
            entry.dir = None;
            let mut refusal = if host_range_accepts(
                entry
                    .manifest
                    .as_ref()
                    .and_then(|m| m["host"].as_str())
                    .unwrap_or("*"),
                PLUGIN_PROTOCOL_VERSION,
            ) {
                None
            } else {
                Some(refusal::host_range(
                    entry
                        .manifest
                        .as_ref()
                        .and_then(|m| m["host"].as_str())
                        .unwrap_or("?"),
                    PLUGIN_PROTOCOL_VERSION,
                ))
            };
            if refusal.is_none()
                && let crate::bundled::BundledSpawn::Sibling(exe) = row.spawn
                && let Some(text) = sibling::refusal(exe, &self.env)
            {
                refusal = Some(text);
                if fresh {
                    entry.state = PluginState::Refused;
                    entry.error = refusal.clone();
                }
            }
            self.apply_entry(ctx, row.id, entry, refusal, None, &cfg, &mut seen)?;
        }
        let plugins_root = ctx.pacer_home.join("plugins");
        let folders = list_plugin_dirs(&plugins_root);
        let mut refused_shadows = self
            .refused_shadows
            .lock()
            .map_err(|_| internal("shadow lock"))?;
        refused_shadows.retain(|id| folders.contains(id));
        let bundled_ids: HashSet<_> = self.bundled.iter().map(|r| r.id).collect();
        for folder in folders {
            if bundled_ids.contains(folder.as_str()) {
                if !refused_shadows.contains(&folder) {
                    append_shadow_log(ctx, &folder)?;
                    refused_shadows.insert(folder.clone());
                }
                continue;
            }
            let dir = plugins_root.join(&folder);
            let raw = read_installed_raw(&dir);
            let (manifest, refusal) = match raw {
                Ok(value) => {
                    let refusal = installed_refusal(&folder, &value);
                    if refusal.is_some() {
                        (None, refusal)
                    } else {
                        match parse_installed_manifest(value) {
                            Ok(m) => (Some(m), None),
                            Err(text) => (None, Some(text)),
                        }
                    }
                }
                Err(text) => (None, Some(text)),
            };
            let grant = cfg.installed.get(&folder);
            self.note_id(&folder);
            let entry = entries
                .entry(folder.clone())
                .or_insert_with(|| new_entry(&folder));
            entry.manifest = manifest;
            entry.bundled = false;
            entry.dir = Some(dir);
            self.apply_entry(ctx, &folder, entry, refusal, grant, &cfg, &mut seen)?;
        }
        entries.retain(|id, _| seen.contains(id));
        if let Ok(mut order) = self.order.lock() {
            order.retain(|id| seen.contains(id));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // Mirrors the TS refresh admission path.
    fn apply_entry(
        &self,
        ctx: &Ctx,
        id: &str,
        entry: &mut InnerEntry,
        refusal: Option<String>,
        grant: Option<&PluginGrant>,
        cfg: &PluginsConfig,
        seen: &mut HashSet<String>,
    ) -> Result<(), CoreError> {
        seen.insert(id.to_owned());
        if let Some(text) = refusal {
            if !entry.bundled {
                entry.manifest = None;
            }
            set_entry_state(
                &self.options,
                ctx,
                id,
                entry,
                PluginState::Refused,
                Some(text),
            )?;
            return Ok(());
        }
        let Some(manifest) = entry.manifest.clone() else {
            return Ok(());
        };
        if observation_policy(&manifest) {
            let fp = observation_fingerprint(&manifest, cfg, id, grant);
            if entry.observation_fingerprint.as_deref() != Some(fp.as_str()) {
                if entry.observation_fingerprint.is_some() {
                    entry.crashes.clear();
                    entry.next_start_at = 0;
                }
                entry.observation_fingerprint = Some(fp);
            }
        }
        if manifest
            .get("contributes")
            .and_then(|c| c.get("planner"))
            .is_some()
        {
            let fp = planner_fingerprint(&manifest, cfg, id, grant);
            if entry.planner_fingerprint.as_deref() != Some(fp.as_str()) {
                entry.planner_fingerprint = Some(fp);
                entry.crashes.clear();
                entry.next_start_at = 0;
            }
        }
        if cfg.is_disabled(id) {
            set_entry_state(&self.options, ctx, id, entry, PluginState::Disabled, None)?;
            return Ok(());
        }
        if !entry.bundled && !grant_covers(&manifest, grant) {
            let msg = needs_grant_message(&manifest);
            set_entry_state(
                &self.options,
                ctx,
                id,
                entry,
                PluginState::NeedsGrant,
                Some(msg),
            )?;
            return Ok(());
        }
        if !enabled(entry.state) && entry.state != PluginState::Failing {
            set_entry_state(&self.options, ctx, id, entry, PluginState::Idle, None)?;
        }
        Ok(())
    }

    pub fn snapshot(&self, ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
        self.refresh(ctx)?;
        let cfg = plugins_config(ctx)?;
        let entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let order = self.order.lock().map_err(|_| internal("order lock"))?;
        let mut out = Vec::new();
        for id in order.iter() {
            let Some(e) = entries.get(id) else {
                continue;
            };
            let grant = cfg
                .installed
                .get(id)
                .map(|g| serde_json::to_value(g).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            out.push(json!({
                "id": id,
                "manifest": e.manifest,
                "bundled": e.bundled,
                "state": wire(e.state),
                "grant": grant,
                "error": e.error,
                "pid": e.native_pid,
                "served": e.served,
                "protocol": e.plugin_protocol,
                "restarts": e.crashes.len(),
                "epoch": format!("{}:{}", e.native_identity, e.native_ui_revision),
                "surfaceEpochs": e.native_surface_revisions,
            }));
        }
        Ok(out)
    }

    pub fn entries(&self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        self.refresh(ctx)?;
        let cfg = plugins_config(ctx)?;
        let entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let order = self.order.lock().map_err(|_| internal("order lock"))?;
        let mut out = Vec::new();
        for id in order.iter() {
            let Some(e) = entries.get(id) else {
                continue;
            };
            let grant = cfg
                .installed
                .get(id)
                .map(|g| serde_json::to_value(g).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            out.push(Entry {
                id: id.clone(),
                manifest: e.manifest.clone(),
                bundled: e.bundled,
                grant,
                state: wire(e.state).into(),
                error: e.error.clone(),
                pid: e.native_pid,
                served: e.served.clone(),
                protocol: e.plugin_protocol.clone(),
                restarts: e.crashes.len(),
            });
        }
        Ok(out)
    }

    pub fn find(
        &self,
        ctx: &Ctx,
        point: &str,
        predicate: impl Fn(&Value) -> bool,
    ) -> Result<Option<String>, CoreError> {
        let entries = self.entries(ctx)?;
        Ok(pacer_plugin_ops::extension::find(
            &entries, point, predicate,
        ))
    }

    pub fn find_all(
        &self,
        ctx: &Ctx,
        point: &str,
        predicate: impl Fn(&Value) -> bool,
    ) -> Result<Vec<String>, CoreError> {
        let entries = self.entries(ctx)?;
        Ok(pacer_plugin_ops::extension::find_all(
            &entries, point, predicate,
        ))
    }

    pub fn mark_ready(
        &self,
        ctx: &Ctx,
        id: &str,
        protocol: &str,
        served: &[String],
    ) -> Result<(), CoreError> {
        self.refresh(ctx)?;
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get_mut(id).ok_or_else(|| unknown_plugin(id))?;
        entry.plugin_protocol = Some(protocol.into());
        entry.served = served.to_vec();
        set_entry_state(&self.options, ctx, id, entry, PluginState::Ready, None)
    }

    pub fn record_crash_at(
        &self,
        ctx: &Ctx,
        id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<(), CoreError> {
        self.refresh(ctx)?;
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get_mut(id).ok_or_else(|| unknown_plugin(id))?;
        if !enabled(entry.state) {
            return Ok(());
        }
        let window = CRASH_WINDOW.as_millis() as u64;
        entry.crashes.retain(|t| now_ms.saturating_sub(*t) < window);
        entry.crashes.push(now_ms);
        if entry.crashes.len() >= CRASH_LIMIT {
            let msg = format!("{reason}; {CRASH_LIMIT} failures within a minute");
            set_entry_state(
                &self.options,
                ctx,
                id,
                entry,
                PluginState::Failing,
                Some(msg),
            )?;
            return Ok(());
        }
        let n = entry.crashes.len();
        let backoff_ms = crash::backoff(n).as_millis() as u64;
        entry.next_start_at = now_ms.saturating_add(backoff_ms.min(MAX_BACKOFF.as_millis() as u64));
        set_entry_state(
            &self.options,
            ctx,
            id,
            entry,
            PluginState::Idle,
            Some(reason.into()),
        )
    }

    pub fn record_crash(&self, ctx: &Ctx, id: &str, reason: &str) -> Result<(), CoreError> {
        let now_ms = (ctx.now * 1000.0) as u64;
        self.record_crash_at(ctx, id, reason, now_ms)
    }

    pub fn reset(&self, ctx: &Ctx, id: &str) -> Result<(), CoreError> {
        self.refresh(ctx)?;
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get_mut(id).ok_or_else(|| unknown_plugin(id))?;
        entry.native_pid = None;
        entry.crashes.clear();
        entry.next_start_at = 0;
        if entry.state == PluginState::Failing {
            entry.state = PluginState::Idle;
        }
        drop(entries);
        self.refresh(ctx)
    }

    pub fn bump_surface(&self, ctx: &Ctx, id: &str, surface: &str) -> Result<(), CoreError> {
        self.refresh(ctx)?;
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get_mut(id).ok_or_else(|| unknown_plugin(id))?;
        let rev = entry
            .native_surface_revisions
            .entry(surface.into())
            .or_insert(0);
        *rev = rev.saturating_add(1);
        Ok(())
    }

    pub fn set_failing(&self, ctx: &Ctx, id: &str, reason: &str) -> Result<(), CoreError> {
        self.refresh(ctx)?;
        let mut entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get_mut(id).ok_or_else(|| unknown_plugin(id))?;
        set_entry_state(
            &self.options,
            ctx,
            id,
            entry,
            PluginState::Failing,
            Some(reason.into()),
        )
    }

    pub fn spawn_spec(&self, ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        crate::spawn::spawn_spec(self, ctx, id)
    }

    pub fn call_authority(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        issue: &crate::seal::CallIssue,
    ) -> Result<Value, CoreError> {
        crate::seal::call_authority(self, ctx, id, method, issue)
    }

    pub fn owner_call(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        deadline_ms: Option<u64>,
        issue: &crate::seal::CallIssue,
    ) -> Result<crate::seal::OwnerCall, CoreError> {
        crate::seal::owner_call(self, ctx, id, method, params, deadline_ms, issue)
    }

    pub(crate) fn with_entry<T>(
        &self,
        ctx: &Ctx,
        id: &str,
        f: impl FnOnce(&InnerEntry, &PluginsConfig, Option<&PluginGrant>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        self.refresh(ctx)?;
        let cfg = plugins_config(ctx)?;
        let entries = self.entries.lock().map_err(|_| internal("registry lock"))?;
        let entry = entries.get(id).ok_or_else(|| unknown_plugin(id))?;
        let grant = cfg.installed.get(id);
        f(entry, &cfg, grant)
    }

    pub(crate) fn bundled_row(&self, id: &str) -> Option<&BundledRow> {
        self.bundled.iter().find(|row| row.id == id)
    }

    pub(crate) fn registry_env(&self) -> &RegistryEnv {
        &self.env
    }
}

fn set_entry_state(
    options: &RegistryOptions,
    ctx: &Ctx,
    id: &str,
    entry: &mut InnerEntry,
    state: PluginState,
    error: Option<String>,
) -> Result<(), CoreError> {
    if entry.state == state && entry.error == error {
        return Ok(());
    }
    entry.state = state;
    entry.error = error.clone();
    if matches!(
        state,
        PluginState::Disabled
            | PluginState::NeedsGrant
            | PluginState::Refused
            | PluginState::Failing
    ) {
        entry.native_ui_revision = entry.native_ui_revision.saturating_add(1);
    }
    if options.read_only || state == PluginState::Starting {
        return Ok(());
    }
    let runtime = matches!(state, PluginState::Ready | PluginState::Idle);
    if runtime && !options.publish_runtime_state {
        return Ok(());
    }
    let _ = publish(
        ctx,
        &[json!({
            "type": "entity",
            "data": {
                "kind": "plugin",
                "id": id,
                "value": { "id": id, "state": wire(state), "error": error }
            }
        })],
    );
    if state == PluginState::Failing {
        let text = format!(
            "Plugin {id} is failing · {}",
            error.as_deref().unwrap_or("unknown error")
        );
        let _ = append_activity(
            ctx,
            json!({"kind":"plugin_state","level":"warn","text": text}),
        );
    }
    Ok(())
}

fn new_entry(_id: &str) -> InnerEntry {
    InnerEntry {
        native_identity: Uuid::new_v4(),
        native_ui_revision: 0,
        native_surface_revisions: BTreeMap::new(),
        manifest: None,
        bundled: false,
        dir: None,
        state: PluginState::Idle,
        error: None,
        served: Vec::new(),
        plugin_protocol: None,
        crashes: Vec::new(),
        next_start_at: 0,
        observation_fingerprint: None,
        planner_fingerprint: None,
        native_pid: None,
    }
}

pub(crate) fn unknown_plugin(id: &str) -> CoreError {
    CoreError::new(Code::UnknownPlugin, format!("unknown plugin {id}"))
}

pub(crate) fn plugin_unavailable(id: &str, state: PluginState, error: Option<&str>) -> CoreError {
    let wire = wire(state);
    let detail = error
        .filter(|text| !text.is_empty())
        .map(|text| format!(": {text}"))
        .unwrap_or_default();
    CoreError::new(
        Code::PluginUnavailable,
        format!("plugin {id} is {wire}{detail}"),
    )
}

pub(crate) fn capability_denied(message: &str) -> CoreError {
    CoreError::new(Code::CapabilityDenied, message)
}

pub(crate) fn invalid_input(message: &str) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub(crate) fn not_found(message: &str) -> CoreError {
    CoreError::new(Code::NotFound, message)
}

pub(crate) fn internal(message: &str) -> CoreError {
    CoreError::new(Code::Internal, message)
}

pub(crate) fn package_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        serde_json::from_str::<Value>(include_str!("../../../package.json"))
            .ok()
            .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "0.0.0".into())
    })
}

pub(crate) fn plugins_config(ctx: &Ctx) -> Result<PluginsConfig, CoreError> {
    match pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        Ok(strategy) => {
            let plugins = pacer_js_json::quoted::from_utf8(strategy["plugins"].clone());
            serde_json::from_value(plugins).map_err(|e| internal(&format!("plugins config: {e}")))
        }
        Err(pacer_config::strategy::StrategyError::Missing(_)) => Ok(PluginsConfig::default()),
        Err(other) => Err(internal(&other.to_string())),
    }
}

fn list_plugin_dirs(root: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(root) else {
        return Vec::new();
    };
    read.filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect()
}

fn read_installed_raw(dir: &Path) -> Result<Value, String> {
    let path = dir.join("pacer-plugin.json");
    let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {path:?}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("invalid JSON in {path:?}: {e}"))
}

fn parse_installed_manifest(raw: Value) -> Result<Value, String> {
    let host = raw
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_owned();
    match parse_manifest(raw) {
        Ok(parsed) => Ok(serde_json::to_value(parsed.wire).unwrap_or(Value::Null)),
        Err(pacer_plugin_host::ManifestError::IncompatibleHost) => {
            Err(refusal::host_range(&host, PLUGIN_PROTOCOL_VERSION))
        }
        Err(e) => Err(format!("invalid plugin manifest: {e}")),
    }
}

fn installed_refusal(folder: &str, manifest: &Value) -> Option<String> {
    static ID: OnceLock<Regex> = OnceLock::new();
    #[allow(clippy::expect_used)] // Constant pattern; compile failure would be a programmer error.
    let id_re = ID.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,63}$").expect("plugin id"));
    let id = manifest["id"].as_str().unwrap_or("");
    if id != folder {
        return Some(refusal::manifest_id_mismatch(id, folder));
    }
    if !id_re.is_match(folder) {
        return Some(refusal::invalid_folder_name(folder));
    }
    let entry = manifest["entry"].as_str().unwrap_or("");
    if entry.is_empty()
        || Path::new(entry).is_absolute()
        || Path::new(entry)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Some(refusal::ENTRY_ESCAPES.into());
    }
    if manifest
        .get("contributes")
        .and_then(|c| c.get("assistant"))
        .is_some()
    {
        return Some(refusal::INSTALLED_ASSISTANT.into());
    }
    if manifest
        .get("contributes")
        .and_then(|c| c.get("hostRunner"))
        .is_some()
        || manifest
            .get("contributes")
            .and_then(|c| c.get("remoteCaller"))
            .is_some()
    {
        return Some(refusal::INSTALLED_HOST_RUNNER.into());
    }
    if !host_range_accepts(
        manifest["host"].as_str().unwrap_or("*"),
        PLUGIN_PROTOCOL_VERSION,
    ) {
        return Some(refusal::host_range(
            manifest["host"].as_str().unwrap_or("?"),
            PLUGIN_PROTOCOL_VERSION,
        ));
    }
    None
}

fn observation_policy(manifest: &Value) -> bool {
    manifest
        .get("contributes")
        .and_then(|c| c.get("policy"))
        .is_some()
        || manifest
            .get("capabilities")
            .and_then(Value::as_array)
            .is_some_and(|caps| {
                caps.iter().any(|c| {
                    matches!(
                        c.get("name").and_then(Value::as_str),
                        Some("tasks.read") | Some("events.subscribe")
                    )
                })
            })
}

pub(crate) fn plugin_config(cfg: &PluginsConfig, id: &str) -> Value {
    cfg.config
        .get(id)
        .map(|m| serde_json::to_value(m).unwrap_or(json!({})))
        .unwrap_or_else(|| json!({}))
}

fn grant_json(grant: Option<&PluginGrant>) -> Value {
    grant
        .map(|g| serde_json::to_value(g).unwrap_or(Value::Null))
        .unwrap_or(Value::Null)
}

fn fingerprint_json(manifest: &Value, config: Value, grant: &Value) -> String {
    serde_json::json!({"manifest": manifest, "config": config, "grant": grant}).to_string()
}

fn observation_fingerprint(
    manifest: &Value,
    cfg: &PluginsConfig,
    id: &str,
    grant: Option<&PluginGrant>,
) -> String {
    fingerprint_json(manifest, plugin_config(cfg, id), &grant_json(grant))
}

fn planner_fingerprint(
    manifest: &Value,
    cfg: &PluginsConfig,
    id: &str,
    grant: Option<&PluginGrant>,
) -> String {
    fingerprint_json(manifest, plugin_config(cfg, id), &grant_json(grant))
}

fn surface_kinds(manifest: &Value) -> Vec<&'static str> {
    SURFACE_KINDS
        .iter()
        .copied()
        .filter(|kind| {
            manifest
                .get("contributes")
                .and_then(|c| c.get("ui"))
                .and_then(|ui| ui.get(kind))
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        })
        .collect()
}

fn workflow_names(manifest: &Value) -> Vec<String> {
    let mut names: Vec<String> = manifest
        .get("contributes")
        .and_then(|c| c.get("workflow"))
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn grant_covers(manifest: &Value, grant: Option<&PluginGrant>) -> bool {
    let Some(grant) = grant else {
        return false;
    };
    let caps = manifest
        .get("capabilities")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !caps.iter().all(|cap| {
        grant
            .capabilities
            .iter()
            .any(|name| cap.get("name").and_then(Value::as_str) == Some(name))
    }) {
        return false;
    }
    for kind in surface_kinds(manifest) {
        if !grant.surfaces.iter().any(|s| s == kind) {
            return false;
        }
    }
    for name in workflow_names(manifest) {
        if !grant.workflows.iter().any(|n| n == &name) {
            return false;
        }
    }
    true
}

fn needs_grant_message(manifest: &Value) -> String {
    let mut parts: Vec<String> = manifest
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|caps| {
            caps.iter()
                .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    parts.extend(
        surface_kinds(manifest)
            .into_iter()
            .map(|k| format!("{k} surfaces")),
    );
    parts.extend(
        workflow_names(manifest)
            .into_iter()
            .map(|n| format!("workflow {n}")),
    );
    format!(
        "needs a grant for {}",
        if parts.is_empty() {
            "no capabilities".into()
        } else {
            parts.join(", ")
        }
    )
}

fn append_shadow_log(ctx: &Ctx, folder: &str) -> Result<(), CoreError> {
    let message = format!("installed folder shadows the bundled plugin {folder}");
    let dir = ctx.pacer_home.join("logs/plugins");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("{folder}.log"));
    let line = format!("{} [refused] {message}\n", chrono_now());
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    Ok(())
}

fn chrono_now() -> String {
    // ISO-8601 UTC with milliseconds, matching the TypeScript plugin log writer.
    use std::time::{SystemTime, UNIX_EPOCH};
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ms = since.as_millis();
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = secs / 86_400;
    let day_secs = secs % 86_400;
    let hours = day_secs / 3600;
    let minutes = (day_secs % 3600) / 60;
    let seconds = day_secs % 60;
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}
