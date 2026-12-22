//! Workflows contributed by plugins from outside this repository (S6.W10, decision B21).
//!
//! The host pages `workflow.definitions` from a live, granted plugin that declares
//! `contributes.workflow`, validates each offered definition completely, and stores it under
//! the origin `plugin:<id>@<version>`. No plugin code runs in the engine: a definition is
//! data, and it is untrusted. A plugin that is disabled, removed, refused, ungranted or whose
//! grant lapses has its stored definitions marked disabled, and a start of one is refused
//! ([`assert_definition_startable`]). Sync never runs on the start-up path: the server
//! spawns it after the listener is bound, and a failure only writes a line to the plugin's
//! log (tag `workflow`).
use crate::defs;
use crate::plugin_store::{self, Incoming, Stored, origin_of, parse_origin};
use crate::validate::check_source;
use pacer_config::yaml_value::Value as Y;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    ctx::unix_now,
};
use pacer_plugin_ops::public::Entry;
use pacer_plugin_registry::Host;
use pacer_plugin_workflow_protocol::{
    WorkflowDefinitionsResult, WorkflowDefinitionsResultWorkflowsItem,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

/// A definition source is at most this many UTF-8 bytes.
pub const SOURCE_MAX_BYTES: usize = 256 * 1024;
/// A prompt file is at most this many UTF-8 bytes.
pub const PROMPT_MAX_BYTES: usize = 64 * 1024;
/// A `workflow.definitions` reply (as a JSON-RPC line) is at most this many bytes.
pub const REPLY_MAX_BYTES: usize = 960 * 1024;
/// At most this many prompt files accompany one definition.
pub const PROMPTS_MAX: usize = 64;
/// One page's deadline.
pub const PAGE_DEADLINE: Duration = Duration::from_secs(10);
/// One plugin's whole page loop.
pub const OVERALL_DEADLINE: Duration = Duration::from_secs(60);
/// Pages one sync reads.
pub const MAX_PAGES: usize = 256;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// Names a plugin declares under `contributes.workflow`.
fn declared_names(entry: &Entry) -> Vec<String> {
    entry
        .manifest
        .as_ref()
        .and_then(|m| m["contributes"]["workflow"].as_object())
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn contributes_workflows(entry: &Entry) -> bool {
    entry
        .manifest
        .as_ref()
        .is_some_and(|m| m["contributes"].get("workflow").is_some())
}

/// The grant lists every declared workflow name. Bundled plugins are trusted.
fn grant_covers(entry: &Entry) -> bool {
    if entry.bundled {
        return true;
    }
    let granted: HashSet<&str> = entry.grant["workflows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    !entry.grant.is_null()
        && declared_names(entry)
            .iter()
            .all(|n| granted.contains(n.as_str()))
}

/// The plugin may contribute and start workflows right now.
pub fn plugin_is_live(entry: Option<&Entry>) -> bool {
    let Some(entry) = entry else { return false };
    matches!(entry.state.as_str(), "idle" | "ready" | "starting") && grant_covers(entry)
}

/// Whether the plugin's stored definitions are to be marked disabled: the plugin is gone,
/// switched off, refused, ungranted, or its grant no longer covers its workflows. A
/// live-but-broken plugin (`failing`) keeps its definitions listed; only starts are refused.
pub fn should_be_disabled(entry: Option<&Entry>) -> bool {
    let Some(entry) = entry else { return true };
    if matches!(entry.state.as_str(), "disabled" | "refused" | "needs_grant") {
        return true;
    }
    !grant_covers(entry)
}

/// A prompt reference is a relative path (no newline, no template, one extension).
fn is_prompt_path(prompt: &str) -> bool {
    if prompt.contains('\n') || prompt.contains("{{") {
        return false;
    }
    let Some(dot) = prompt.rfind('.') else {
        return false;
    };
    let (stem, ext) = (&prompt[..dot], &prompt[dot + 1..]);
    let path_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-');
    !stem.is_empty()
        && !ext.is_empty()
        && stem.chars().all(path_char)
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
}

/// A stored prompt key can never name anything outside the definition: relative, forward
/// slashes only, no `.` or `..` segment, no empty segment, no control character.
fn is_safe_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && !key.contains('\\')
        && !key.chars().any(char::is_control)
        && key
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..")
}

/// `prompt:` path values a definition refers to.
fn prompt_paths(def: &Y) -> Vec<String> {
    let mut out = Vec::new();
    let Some(steps) = def.get("steps").and_then(Y::as_object) else {
        return out;
    };
    for step in steps.values() {
        let kind = step.get("type").and_then(Y::as_str).unwrap_or("");
        let prompt = match kind {
            "agent" | "generate" => step.get("prompt").and_then(Y::as_str),
            "fanout" => step
                .get("each")
                .and_then(|e| e.get("prompt"))
                .and_then(Y::as_str),
            _ => None,
        };
        if let Some(p) = prompt.filter(|p| is_prompt_path(p)) {
            out.push(p.to_owned());
        }
    }
    out
}

/// A definition that passed every check.
#[derive(Debug)]
pub struct Accepted {
    pub name: String,
    pub version: i64,
    pub id: String,
    pub def: Y,
    pub source: String,
    pub prompts: BTreeMap<String, String>,
}

/// Whether a reply fits the host's cap, counted as the JSON-RPC line it arrived in.
pub fn reply_fits(result: &Value) -> bool {
    serde_json::to_string(&json!({"jsonrpc": "2.0", "id": 0, "result": result}))
        .is_ok_and(|line| line.len() < REPLY_MAX_BYTES)
}

/// Validates one offered definition. The plugin's text is untrusted: sizes, the declared
/// name, the namespace `<plugin id>/`, the id and version agreeing with the offer, the full
/// `workflow.validate` rules, and every referenced prompt present and safe. `Err` is the
/// diagnostic.
pub fn check_item(
    plugin_id: &str,
    declared: &HashSet<String>,
    item: &WorkflowDefinitionsResultWorkflowsItem,
) -> Result<Accepted, String> {
    let name: &str = &item.name;
    let source: &str = &item.source;
    if source.len() > SOURCE_MAX_BYTES {
        return Err(format!(
            "workflow '{name}' source exceeds {SOURCE_MAX_BYTES} bytes"
        ));
    }
    if item.prompts.len() > PROMPTS_MAX {
        return Err(format!(
            "workflow '{name}' offers more than {PROMPTS_MAX} prompt files"
        ));
    }
    let mut prompts = BTreeMap::new();
    for (key, text) in &item.prompts {
        let (key, text): (&str, &str) = (key, text);
        if text.len() > PROMPT_MAX_BYTES {
            return Err(format!(
                "workflow '{name}' prompt '{key}' exceeds {PROMPT_MAX_BYTES} bytes"
            ));
        }
        if !is_safe_key(key) {
            return Err(format!(
                "workflow '{name}' prompt path '{key}' is not a plain relative path"
            ));
        }
        prompts.insert(key.to_owned(), text.to_owned());
    }
    if !declared.contains(name) {
        return Err(format!(
            "workflow name '{name}' is not declared in contributes.workflow"
        ));
    }
    if bundled_namespace_taken(plugin_id) {
        return Err(format!(
            "plugin id '{plugin_id}' is a built-in workflow namespace; it cannot contribute workflows"
        ));
    }
    let expected = format!("{plugin_id}/{name}");
    let checked = check_source(source);
    let Some(def) = checked.def.filter(|_| checked.errors.is_empty()) else {
        let shown: Vec<String> = checked
            .errors
            .iter()
            .map(|e| {
                if e.path.is_empty() {
                    e.message.clone()
                } else {
                    format!("{}: {}", e.path, e.message)
                }
            })
            .collect();
        let shown = if shown.is_empty() {
            "parse failed".to_owned()
        } else {
            shown.join("; ")
        };
        return Err(format!("invalid workflow '{name}': {shown}"));
    };
    let id = def.get("id").and_then(Y::as_str).unwrap_or("").to_owned();
    if id != expected {
        if !id.starts_with(&format!("{plugin_id}/")) {
            return Err(format!(
                "workflow id '{id}' is outside plugin namespace '{plugin_id}/'"
            ));
        }
        return Err(format!(
            "workflow id '{id}' does not match declared name '{expected}'"
        ));
    }
    let offered = item.version.get();
    let version = def.get("version").and_then(Y::as_f64).unwrap_or(-1.0);
    if offered > MAX_SAFE_INTEGER || version != offered as f64 {
        return Err(format!(
            "workflow '{name}' version {offered} does not match source version {version}"
        ));
    }
    for path in prompt_paths(&def) {
        if !is_safe_key(&path) {
            return Err(format!(
                "workflow '{name}' prompt '{path}' is not a plain relative path"
            ));
        }
        if !prompts.contains_key(&path) {
            return Err(format!("workflow '{name}' missing prompt '{path}'"));
        }
    }
    Ok(Accepted {
        name: name.to_owned(),
        version: offered as i64,
        id,
        def,
        source: source.to_owned(),
        prompts,
    })
}

fn bundled_namespace_taken(plugin_id: &str) -> bool {
    plugin_store::bundled_namespaces()
        .iter()
        .any(|n| n == plugin_id)
}

fn note(host: &Host, plugin_id: &str, message: &str) {
    host.log_tagged(plugin_id, "workflow", message);
}

fn internal(message: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, message.to_string())
}

fn now_ctx(ctx: &Ctx) -> Ctx {
    Ctx {
        now: unix_now(),
        ..ctx.clone()
    }
}

/// Waits between retries of a store job that found the database busy.
pub const BUSY_RETRY_MS: [u64; 4] = [25, 100, 400, 1600];

fn is_busy(error: &CoreError) -> bool {
    let text = error.message.to_lowercase();
    text.contains("locked") || text.contains("busy")
}

/// Runs one store job off the async threads. A busy database is retried with a bounded
/// backoff (TypeScript: 25, 100, 400, 1600 ms); the job may therefore run more than once
/// and must be repeatable.
async fn store_job<T: Send + 'static>(
    ctx: &Ctx,
    job: impl Fn(&mut rusqlite::Connection, f64) -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    store_job_retrying(ctx, &BUSY_RETRY_MS, job).await
}

/// [`store_job`] with its own retry waits (none: the store's own 5 s busy wait is all).
async fn store_job_retrying<T: Send + 'static>(
    ctx: &Ctx,
    waits: &'static [u64],
    job: impl Fn(&mut rusqlite::Connection, f64) -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    let ctx = now_ctx(ctx);
    tokio::task::spawn_blocking(move || {
        let mut attempt = 0;
        loop {
            match defs::with_store(&ctx, |db| job(db, ctx.now)) {
                Err(e) if is_busy(&e) && attempt < waits.len() => {
                    std::thread::sleep(Duration::from_millis(waits[attempt]));
                    attempt += 1;
                }
                Err(e) if is_busy(&e) => {
                    return Err(CoreError::new(
                        e.code,
                        format!(
                            "gave up after {} retries, database is busy: {}",
                            waits.len(),
                            e.message
                        ),
                    ));
                }
                other => return other,
            }
        }
    })
    .await
    .map_err(internal)?
}

fn entry_of(ctx: &Ctx, host: &Host, plugin_id: &str) -> Result<Option<Entry>, CoreError> {
    Ok(host.snapshot(ctx)?.into_iter().find(|e| e.id == plugin_id))
}

/// What a sync of one plugin did.
#[derive(Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The plugin does not contribute workflows, is not live, or declares none.
    Skipped,
    /// The page loop ended (cleanly or with a diagnostic).
    Done,
}

/// Pages `workflow.definitions` from one live plugin and stores what validates. A bad
/// definition is a diagnostic in the plugin's log and is not stored; the others on the same
/// and later pages are. Never an error to the caller: failures are diagnostics.
pub async fn sync_plugin(ctx: &Ctx, host: &Host, plugin_id: &str) -> SyncOutcome {
    let outcome = sync_pages(ctx, host, plugin_id).await;
    if outcome == SyncOutcome::Done {
        // A disable or remove that landed while pages were in flight must win over the
        // `disabled = 0` the stores above wrote: settle the flag from the live state.
        // Write, then read the registry again: if the plugin changed state while the
        // write ran, write again (bounded), so a stale value never stays.
        let mut written: Option<bool> = None;
        for _ in 0..4 {
            let disabled = match entry_of(ctx, host, plugin_id) {
                Ok(entry) => should_be_disabled(entry.as_ref()),
                Err(_) => break,
            };
            if written == Some(disabled) {
                break;
            }
            let id = plugin_id.to_owned();
            if let Err(e) = store_job(ctx, move |db, _| {
                plugin_store::set_plugin_disabled(db, &id, disabled).map(|_| ())
            })
            .await
            {
                note(
                    host,
                    plugin_id,
                    &format!("workflow flag not settled: {}", e.message),
                );
                break;
            }
            written = Some(disabled);
        }
    }
    outcome
}

async fn sync_pages(ctx: &Ctx, host: &Host, plugin_id: &str) -> SyncOutcome {
    let entry = match entry_of(ctx, host, plugin_id) {
        Ok(Some(entry)) => entry,
        Ok(None) => return SyncOutcome::Skipped,
        Err(e) => {
            note(
                host,
                plugin_id,
                &format!("workflow sync could not list plugins: {}", e.message),
            );
            return SyncOutcome::Skipped;
        }
    };
    if !contributes_workflows(&entry) || !plugin_is_live(Some(&entry)) {
        return SyncOutcome::Skipped;
    }
    // A bundled plugin whose definitions are compiled in has nothing to page.
    if entry.bundled && !host.has_builtin(plugin_id) {
        return SyncOutcome::Skipped;
    }
    let declared: HashSet<String> = declared_names(&entry).into_iter().collect();
    if declared.is_empty() {
        return SyncOutcome::Skipped;
    }
    let version = entry
        .manifest
        .as_ref()
        .and_then(|m| m["version"].as_str())
        .unwrap_or("0")
        .to_owned();
    let origin = origin_of(plugin_id, &version);
    let id = plugin_id.to_owned();
    if let Err(e) = store_job(ctx, move |db, _| {
        plugin_store::backfill_invalid(db, Some(&id))?;
        plugin_store::set_plugin_disabled(db, &id, false).map(|_| ())
    })
    .await
    {
        note(
            host,
            plugin_id,
            &format!("workflow sync stopped: {}", e.message),
        );
        return SyncOutcome::Done;
    }
    let started = Instant::now();
    let mut seen: HashSet<String> = HashSet::new();
    let mut after: Option<String> = None;
    let mut finished = false;
    for _ in 0..MAX_PAGES {
        if started.elapsed() > OVERALL_DEADLINE {
            note(
                host,
                plugin_id,
                &format!(
                    "workflow.definitions exceeded overall sync deadline ({} ms); stopping",
                    OVERALL_DEADLINE.as_millis()
                ),
            );
            return SyncOutcome::Done;
        }
        let params = after
            .as_ref()
            .map_or_else(|| json!({}), |a| json!({"after": a}));
        let raw = match host
            .call(
                ctx,
                plugin_id,
                "workflow.definitions",
                params,
                PAGE_DEADLINE,
            )
            .await
        {
            Ok(raw) => raw,
            Err(e) => {
                note(
                    host,
                    plugin_id,
                    &format!("workflow.definitions failed: {}", e.message()),
                );
                return SyncOutcome::Done;
            }
        };
        if !reply_fits(&raw) {
            note(
                host,
                plugin_id,
                "workflow.definitions reply exceeds 960 KiB",
            );
            return SyncOutcome::Done;
        }
        let page: WorkflowDefinitionsResult = match serde_json::from_value(raw) {
            Ok(page) => page,
            Err(e) => {
                note(
                    host,
                    plugin_id,
                    &format!("workflow.definitions returned an invalid page: {e}"),
                );
                return SyncOutcome::Done;
            }
        };
        if page.workflows.len() > 1 {
            note(
                host,
                plugin_id,
                "workflow.definitions returned more than one workflow in a page",
            );
            return SyncOutcome::Done;
        }
        let mut accepted = Vec::new();
        for item in &page.workflows {
            match check_item(plugin_id, &declared, item) {
                Ok(a) => {
                    let key = format!("{}@{}", a.name, a.version);
                    if !seen.insert(key.clone()) {
                        note(
                            host,
                            plugin_id,
                            &format!("duplicate workflow '{key}' across pages; stopping"),
                        );
                        return SyncOutcome::Done;
                    }
                    accepted.push(a);
                }
                Err(reason) => note(host, plugin_id, &reason),
            }
        }
        let (pid, org) = (plugin_id.to_owned(), origin.clone());
        match store_job(ctx, move |db, now| {
            let mut notes = Vec::new();
            for a in &accepted {
                let incoming = Incoming {
                    plugin_id: &pid,
                    origin: &org,
                    def: &a.def,
                    id: &a.id,
                    version: a.version,
                    source: &a.source,
                    prompts: &a.prompts,
                };
                let line = match plugin_store::store(db, &incoming, now)? {
                    Stored::Created | Stored::Same => continue,
                    Stored::Superseded => format!(
                        "definition {}@{} superseded with plugin source",
                        a.id, a.version
                    ),
                    Stored::Pinned => format!(
                        "definition {}@{} has pinned running runs; not superseded",
                        a.id, a.version
                    ),
                    Stored::Mismatch => format!(
                        "definition {}@{} already exists with a different source; not stored",
                        a.id, a.version
                    ),
                    Stored::Refused(why) => {
                        format!("definition {}@{} not stored: {why}", a.id, a.version)
                    }
                };
                notes.push(line);
            }
            Ok(notes)
        })
        .await
        {
            Ok(lines) => lines.iter().for_each(|l| note(host, plugin_id, l)),
            Err(e) => {
                note(
                    host,
                    plugin_id,
                    &format!("workflow sync stopped: {}", e.message),
                );
                return SyncOutcome::Done;
            }
        }
        match page.next.map(String::from) {
            None => {
                finished = true;
                break;
            }
            Some(next) if after.as_deref() == Some(next.as_str()) => {
                note(
                    host,
                    plugin_id,
                    "workflow.definitions repeated its cursor; stopping",
                );
                break;
            }
            Some(next) => after = Some(next),
        }
    }
    if !finished {
        note(
            host,
            plugin_id,
            &format!("workflow.definitions exceeded {MAX_PAGES} pages or stopped early; stopping"),
        );
    }
    let id = plugin_id.to_owned();
    match store_job(ctx, move |db, _| {
        plugin_store::revalidate_stored(db, &id, &seen)
    })
    .await
    {
        Ok(marked) => {
            for key in marked {
                note(
                    host,
                    plugin_id,
                    &format!("stored definition {key} no longer validates; marked invalid"),
                );
            }
        }
        Err(e) => note(
            host,
            plugin_id,
            &format!("workflow revalidation failed: {}", e.message),
        ),
    }
    SyncOutcome::Done
}

/// Sets every stored plugin definition's `disabled` flag from the live registry state, and
/// adopts the bundled rows the TypeScript service seeded under a plugin origin (F7).
/// Definitions in a built-in namespace are never disabled.
pub async fn reconcile_flags(ctx: &Ctx, host: &Host) -> Result<(), CoreError> {
    let entries = host.snapshot(ctx)?;
    store_job(ctx, move |db, now| {
        if plugin_store::adopt_legacy_bundled(db)? > 0 {
            defs::ensure_bundled(db, now)?;
        }
        let reserved = plugin_store::bundled_namespaces();
        let ids = plugin_store::plugin_ids_with_definitions(db)?;
        if ids.is_empty() {
            return Ok(());
        }
        plugin_store::backfill_invalid(db, None)?;
        for id in ids.iter().filter(|id| !reserved.contains(id)) {
            let entry = entries.iter().find(|e| &e.id == id);
            plugin_store::set_plugin_disabled(db, id, should_be_disabled(entry))?;
        }
        Ok(())
    })
    .await
}

/// Start-up and refresh sync: reconcile flags, then page every live contributing plugin.
/// Every failure is a diagnostic; nothing here can fail the service.
pub async fn sync_all(ctx: &Ctx, host: &Host) {
    if let Err(e) = reconcile_flags(ctx, host).await {
        eprintln!("pacer: workflow sync reconcile failed: {}", e.message);
    }
    let targets: Vec<String> = match host.snapshot(ctx) {
        Ok(entries) => entries
            .iter()
            .filter(|e| contributes_workflows(e) && plugin_is_live(Some(e)))
            .map(|e| e.id.clone())
            .collect(),
        Err(e) => {
            eprintln!("pacer: workflow sync could not list plugins: {}", e.message);
            return;
        }
    };
    for id in targets {
        sync_plugin(ctx, host, &id).await;
    }
}

/// Marks every definition plugin `plugin_id` contributed disabled.
pub async fn disable_plugin(ctx: &Ctx, plugin_id: &str) -> Result<(), CoreError> {
    let id = plugin_id.to_owned();
    // No retries of its own: the answer to a disable or remove waits for the store's own
    // 5 s busy wait at most, and the start gate refuses from live state meanwhile.
    store_job_retrying(ctx, &[], move |db, _| {
        plugin_store::set_plugin_disabled(db, &id, true).map(|_| ())
    })
    .await
}

/// What a plugin operation that just succeeded means for its workflows: `plugin.enable`
/// syncs them, `plugin.disable` and `plugin.remove` disable them. Never fails the caller.
pub async fn after_plugin_operation(ctx: &Ctx, host: &Host, op: &str, plugin_id: &str) {
    match op {
        "plugin.enable" => {
            sync_plugin(ctx, host, plugin_id).await;
        }
        "plugin.disable" | "plugin.remove" => {
            if let Err(e) = disable_plugin(ctx, plugin_id).await {
                note(
                    host,
                    plugin_id,
                    &format!("workflow disable failed: {}", e.message),
                );
            }
        }
        _ => {}
    }
}

fn not_allowed(message: String) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

/// Refuses starting a plugin-origin definition when its plugin is not live (disabled,
/// removed, refused, failing, ungranted, or its grant misses this name). Other origins are
/// unrestricted here.
pub fn assert_plugin_allows_start(
    ctx: &Ctx,
    host: &Host,
    origin: &str,
    def_id: &str,
) -> Result<(), CoreError> {
    let Some((plugin_id, _)) = parse_origin(origin) else {
        return Ok(());
    };
    let entry = entry_of(ctx, host, plugin_id)?;
    let entry = match entry {
        Some(entry) if plugin_is_live(Some(&entry)) => entry,
        other => {
            let state = other.as_ref().map_or("removed", |e| e.state.as_str());
            return Err(not_allowed(format!(
                "workflow '{def_id}' cannot start: plugin '{plugin_id}' is {state}"
            )));
        }
    };
    if entry.bundled {
        return Ok(());
    }
    let prefix = format!("{plugin_id}/");
    if let Some(name) = def_id.strip_prefix(&prefix) {
        let granted = entry.grant["workflows"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name)));
        if !granted {
            return Err(not_allowed(format!(
                "workflow '{def_id}' cannot start: plugin grant does not cover '{name}'"
            )));
        }
    }
    Ok(())
}

/// The gate a run start applies to a definition reference (`id@version` or `id`): unknown,
/// invalid, disabled, or contributed by a plugin that is not live is refused. A plugin
/// definition whose plugin is live again has its stale disabled flag cleared. (The run
/// engine, S6.W2, calls this before it creates a run.)
pub fn assert_definition_startable(ctx: &Ctx, host: &Host, def_ref: &str) -> Result<(), CoreError> {
    definition_startable(ctx, host, def_ref, true)
}

/// Check a candidate without changing its stored disabled flag.
pub fn probe_definition_startable(ctx: &Ctx, host: &Host, def_ref: &str) -> Result<(), CoreError> {
    definition_startable(ctx, host, def_ref, false)
}

/// The state of the bundled plugin that owns a compiled-in workflow's namespace (`pacer-dev/...`)
/// while that plugin is not on; `None` for any other definition. A strategy file that cannot be read is
/// the error: nobody can tell whether the person switched the plugin off, so a start is refused, as in TypeScript.
pub fn bundled_workflow_plugin_off(
    ctx: &Ctx,
    origin: Option<&str>,
    id: Option<&str>,
) -> Result<Option<(String, String)>, CoreError> {
    let Some(namespace) = id
        .filter(|_| origin == Some(crate::bundled::ORIGIN))
        .and_then(|id| id.split('/').next())
    else {
        return Ok(None);
    };
    Ok(pacer_plugin_ops::bundled::state(ctx, namespace)?
        .filter(|state| !state.is_on())
        .map(|state| (namespace.to_owned(), state.state.to_owned())))
}

/// Shows the compiled-in `pacer-dev` workflows of `rows` (`list_definitions`) as disabled while
/// their plugin is off, as the plugin's rows are in TypeScript. `listDefinitions` reads no plugin
/// configuration, so a strategy file that cannot be read leaves the stored flag as it is and never
/// fails the caller.
pub fn show_bundled_off(ctx: &Ctx, rows: &mut [Value]) {
    for row in rows {
        if let Ok(Some(_)) =
            bundled_workflow_plugin_off(ctx, row["origin"].as_str(), row["id"].as_str())
        {
            row["disabled"] = Value::Bool(true);
        }
    }
}

fn definition_startable(
    ctx: &Ctx,
    host: &Host,
    def_ref: &str,
    apply: bool,
) -> Result<(), CoreError> {
    let row = defs::with_store(ctx, |db| plugin_store::row_by_ref(db, def_ref))?
        .ok_or_else(|| CoreError::new(Code::NotFound, format!("unknown workflow '{def_ref}'")))?;
    let shown = format!("{}@{}", row.id, row.version);
    if row.invalid {
        return Err(not_allowed(format!("workflow '{shown}' is invalid")));
    }
    if parse_origin(&row.origin).is_some() {
        assert_plugin_allows_start(ctx, host, &row.origin, &row.id)?;
        if apply
            && row.disabled
            && let Some((plugin_id, _)) = parse_origin(&row.origin)
        {
            let _ = defs::with_store(ctx, |db| {
                plugin_store::set_plugin_disabled(db, plugin_id, false)
            });
        }
    } else {
        if let Some((plugin_id, state)) =
            bundled_workflow_plugin_off(ctx, Some(&row.origin), Some(&row.id))?
        {
            return Err(not_allowed(format!(
                "workflow '{}' cannot start: plugin '{plugin_id}' is {state}",
                row.id
            )));
        }
        if row.disabled {
            return Err(not_allowed(format!("workflow '{shown}' is disabled")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_database_is_told_from_other_failures() {
        let busy = |m: &str| is_busy(&CoreError::new(Code::Internal, m.to_owned()));
        assert!(busy("database is locked"));
        assert!(busy("SQLITE_BUSY: the database file is busy"));
        assert!(!busy("no such table: workflow_defs"));
    }
}
