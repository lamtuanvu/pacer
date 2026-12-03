//! Native `host.check`: the port of `prepareCheck` / `performCheck` in
//! `src/remote/hosts.ts`. Every SSH leg is one S2 extension call into the
//! bundled host runner plugin (SEC-6); all decisions, texts and the
//! `state/host-checks.json` write are Rust's, so the reply and job steps match
//! the TypeScript reference byte for byte.
#![allow(clippy::result_large_err)]
use crate::jobs::Jobs;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    fsutil::write_private,
};
use pacer_lifecycle::hosts;
use pacer_plugin_ops::{extension::ExtensionCalls, public::Entry};
use pacer_repos::git_read_unmarked;
use serde_json::{Map, Value, json};
use std::{future::Future, pin::Pin, time::Duration};

type FutureResult<'a> = Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>>;

/// The `alias` and optional `repo` request, after `admit` has validated them.
pub struct Prepared {
    pub alias: String,
    pub repo: Option<String>,
    host: Value,
    strategy: Value,
    local: Value,
    repos: Vec<(String, String)>,
    names: Vec<String>,
}

/// `configured`, `localRepo`, `prepareCheck` (`src/remote/hosts.ts:44-56,136-143`).
/// Errors here are the same refusals `admit` already reports; it returns `None`
/// only when TypeScript would too (an unreadable strategy or checkout).
pub fn prepare(ctx: &Ctx, alias: &str, repo: Option<&str>) -> Result<Option<Prepared>, CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .map_err(|_| CoreError::new(Code::Internal, "strategy unavailable"))?;
    let Some(host) = strategy["hosts"].get(alias).cloned() else {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("unknown host {alias}"),
        ));
    };
    let local = local_repo(ctx, repo.unwrap_or(""));
    if repo.is_some()
        && (local["key"].as_str().is_none_or(str::is_empty)
            || host["repos"].get(local["key"].as_str().unwrap_or("")).is_none())
    {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("repo not mapped on {alias}"),
        ));
    }
    let repos: Vec<(String, String)> = if let Some(key) = local["key"].as_str().filter(|k| !k.is_empty()) {
        match host["repos"].get(key).and_then(Value::as_str) {
            Some(path) => vec![(key.to_owned(), path.to_owned())],
            None => host_repos(&host),
        }
    } else {
        host_repos(&host)
    };
    let mut agents = std::collections::BTreeSet::new();
    if let Some(object) = strategy["runners"].as_object() {
        for runner in object.values() {
            if runner["host"].as_str() == Some(alias)
                && let Some(agent) = runner["agent"].as_str()
            {
                agents.insert(agent.to_owned());
            }
        }
    }
    let full = host["session"].as_str() == Some("full");
    let mut names = vec!["ssh".to_owned()];
    if full {
        names.push("glibc".into());
    }
    names.extend(["git".to_owned(), "setsid".into()]);
    if !full {
        names.extend(["script".to_owned(), "tail".into()]);
    }
    if agents.contains("codex") {
        names.push("codex".into());
    }
    if agents.contains("claude-code") {
        names.push("claude".into());
    }
    names.push("account homes".into());
    for (key, _) in &repos {
        names.push(format!("checkout {key}"));
        names.push(format!("identity {key}"));
    }
    Ok(Some(Prepared {
        alias: alias.to_owned(),
        repo: repo.map(str::to_owned),
        host,
        strategy,
        local,
        repos,
        names,
    }))
}

fn host_repos(host: &Value) -> Vec<(String, String)> {
    host["repos"]
        .as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(key, path)| path.as_str().map(|p| (key.clone(), p.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// `localRepo` (`src/remote/hosts.ts:50-57`); git reads are bounded like `ctx.run`.
pub fn local_repo(_ctx: &Ctx, path: &str) -> Value {
    let git = |args: &[&str]| -> String {
        git_read_unmarked(path, args, GIT_TIMEOUT)
            .filter(|(code, _)| *code == 0)
            .map(|(_, stdout)| js_trim(&stdout).to_owned())
            .unwrap_or_default()
    };
    let origin = git(&["remote", "get-url", "origin"]);
    let key = repo_key(&origin).unwrap_or_default();
    json!({"origin": origin, "key": key,
        "name": git(&["config", "user.name"]), "email": git(&["config", "user.email"])})
}

const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// `repoKey` (`src/config/hosts.ts:19-32`) for the URL forms the fixtures use.
pub fn repo_key(url: &str) -> Option<String> {
    let (host, path) = if let Some((user, rest)) = url.split_once('@')
        && !user.is_empty()
        && !user.contains(['/', ' ', ':'])
        && let Some((host, path)) = rest.split_once(':')
        && !host.is_empty()
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !path.is_empty()
        && !path.bytes().any(|b| b == b' ')
    {
        (host, path)
    } else {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("ssh://"))
            .filter(|rest| !rest.contains(['?', '#', '@']))?;
        let (host, path) = rest.split_once('/')?;
        if host.is_empty() || path.is_empty() {
            return None;
        }
        (host, path)
    };
    let key = format!("{host}/{path}").to_lowercase();
    let key = key.strip_suffix(".git").unwrap_or(&key).to_owned();
    hosts::canonical(&key).then_some(key)
}

/// `pluginAvailabilityReason` (`src/remote/eligibility.ts:23-35`).
fn plugin_availability(entries: &[Entry]) -> Option<String> {
    let state = |id: &str| -> Option<String> {
        entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.state.clone())
    };
    for (id, label) in [
        ("pacer-remote-caller", "SSH remote caller"),
        ("pacer-ssh", "SSH host runner"),
    ] {
        match state(id) {
            None => return Some(format!("{label} plugin {id} is unavailable")),
            Some(state) if !["idle", "starting", "ready"].contains(&state.as_str()) => {
                return Some(format!("{label} plugin {id} is {state}"));
            }
            _ => {}
        }
    }
    None
}

/// One step-tracking handle over the injected job runtime.
pub struct Steps<'a> {
    ctx: &'a Ctx,
    id: &'a str,
    jobs: &'a dyn Jobs,
}

impl<'a> Steps<'a> {
    /// A handle that writes to a job; `id` may be empty for a no-op tracker.
    pub fn new(ctx: &'a Ctx, id: &'a str, jobs: &'a dyn Jobs) -> Self {
        Self { ctx, id, jobs }
    }
    fn change(&self, name: &str, state: &str, detail: Option<&str>) {
        let _ = self.jobs.step(self.ctx, self.id, name, state, detail);
    }
    fn start(&self, name: &str) {
        self.change(name, "running", None);
    }
    fn pass(&self, name: &str, detail: &str) {
        self.change(name, "passed", Some(detail));
    }
    fn fail(&self, name: &str, detail: &str) {
        self.change(name, "failed", Some(detail));
    }
    fn skip(&self, name: &str, detail: &str) {
        self.change(name, "skipped", Some(detail));
    }
}

/// Start the check job. The HTTP door returns the `running` row immediately,
/// as `checkJob` does under the serve daemon; stdio has no daemon, so
/// TypeScript's `startJob` returns the *settled* job and we do the same.
pub fn start<'a>(
    ctx: &'a Ctx,
    params: Value,
    jobs: &'a (dyn Jobs + 'a),
    plugins: Box<dyn ExtensionCalls>,
    wait: bool,
) -> FutureResult<'a> {
    Box::pin(async move {
        let alias = params["alias"].as_str().unwrap_or_default().to_owned();
        let repo = params["repo"].as_str().map(str::to_owned);
        let Some(prepared) = prepare(ctx, &alias, repo.as_deref())? else {
            return Err(CoreError::new(Code::Internal, "host check could not start"));
        };
        let names: Vec<&str> = prepared.names.iter().map(String::as_str).collect();
        let (mut job, created) = jobs.start(ctx, "host.check", &alias, &names)?;
        let id = job["id"].as_str().unwrap_or_default().to_owned();
        if !created {
            // `startJob` returns the existing running job without running work.
            return Ok(json!({"job": job}));
        }
        let work_jobs: Box<dyn Jobs> = Box::new(crate::jobs::FileJobs);
        if wait {
            let steps = Steps::new(ctx, &id, work_jobs.as_ref());
            let result = perform(ctx, &prepared, &steps, plugins).await;
            let _ = work_jobs.settle(ctx, &id, result.as_ref().err());
            return Ok(json!({"job": work_jobs.get(ctx, &id).unwrap_or(job)}));
        }
        // `performCheck` starts "ssh" before its first await, so the row the
        // caller sees already has that step running.
        let _ = jobs.step(ctx, &id, "ssh", "running", None);
        job = jobs.get(ctx, &id).unwrap_or(job);
        let work_ctx = ctx.clone();
        tokio::spawn(async move {
            let steps = Steps::new(&work_ctx, &id, work_jobs.as_ref());
            let result = perform(&work_ctx, &prepared, &steps, plugins).await;
            let _ = work_jobs.settle(&work_ctx, &id, result.as_ref().err());
        });
        Ok(json!({"job": job}))
    })
}

/// The reference `performCheck` (`src/remote/hosts.ts:153-227`).
pub async fn perform(
    ctx: &Ctx,
    prepared: &Prepared,
    steps: &Steps<'_>,
    mut plugins: Box<dyn ExtensionCalls>,
) -> Result<Value, CoreError> {
    let mut checks: Vec<Value> = Vec::new();
    let mut facts = json!({"os": null, "arch": null, "glibc": null, "git": null, "setsid": null, "tools": {}});
    let add = |checks: &mut Vec<Value>, name: &str, ok: bool, detail: &str, steps: &Steps<'_>| {
        checks.push(json!({"name": name, "ok": ok, "detail": detail}));
        if detail == "skipped" {
            steps.skip(name, detail);
        } else if ok {
            steps.pass(name, detail);
        } else {
            steps.fail(name, detail);
        }
    };
    let finish = |ctx: &Ctx, prepared: &Prepared, checks: &[Value], facts: &Value| -> Result<Value, CoreError> {
        let result = json!({"ok": checks.iter().all(|c| truthy(&c["ok"])), "checks": checks, "facts": facts});
        let path = ctx.pacer_home.join("state").join("host-checks.json");
        let mut stored: Map<String, Value> = fs_read_json(&path).unwrap_or_default();
        stored.insert(prepared.alias.clone(), json!({"at": json_number(ctx.now), "ok": result["ok"].clone(),
            "checks": result["checks"].clone(), "facts": result["facts"].clone()}));
        write_private(&path, &serde_json::to_vec(&Value::Object(stored)).unwrap_or_default())
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        Ok(json!({"alias": prepared.alias, "ok": result["ok"].clone(), "checks": result["checks"].clone(), "facts": result["facts"].clone()}))
    };

    steps.start("ssh");
    let unavailable = match plugins.entries(ctx).await {
        Ok(entries) => plugin_availability(&entries),
        Err(_) => Some("SSH plugin availability check failed".to_owned()),
    };
    let probe = if unavailable.is_some() {
        None
    } else {
        extension(&mut plugins, ctx, "pacer-ssh", "host.checkConfigured",
            json!({"alias": prepared.alias})).await.ok()
    };
    if probe.as_ref().is_none_or(|p| !truthy(&p["ok"])) {
        let reason = unavailable.or_else(|| Some("unreachable".to_owned())).unwrap_or_default();
        for name in &prepared.names {
            add(&mut checks, name, false, if name == "ssh" { &reason } else { "skipped" }, steps);
        }
        return finish(ctx, prepared, &checks, &facts);
    }
    let probe = probe.unwrap_or_default();
    add(&mut checks, "ssh", true, "", steps);
    steps.start("git");
    let tools = &probe["facts"];
    let os = string_or_null(&tools["os"]);
    let glibc = string_or_null(&tools["glibc"]);
    let arch = string_or_null(&tools["arch"]);
    let git_raw = string_or_null(&tools["git"]);
    let git = git_raw
        .as_deref()
        .map(|text| text.strip_prefix("git version ").unwrap_or(text).trim_start().to_owned());
    let setsid = string_or_null(&tools["setsid"]);
    facts["os"] = json!(os);
    facts["glibc"] = json!(glibc);
    facts["arch"] = json!(arch);
    facts["git"] = json!(git);
    facts["setsid"] = json!(setsid);
    let mut tool_map = Map::new();
    if let Some(codex) = string_or_null(&tools["codex"]) {
        tool_map.insert("codex".into(), json!(codex));
    }
    if let Some(claude) = string_or_null(&tools["claude"]) {
        tool_map.insert("claude".into(), json!(claude));
    }
    facts["tools"] = Value::Object(tool_map);

    let full = prepared.host["session"].as_str() == Some("full");
    if full && os.as_deref() == Some("Linux") {
        steps.start("glibc");
        let (ok, detail) = match glibc.as_deref().and_then(parse_version) {
            Some((major, minor)) if major > 2 || (major == 2 && minor >= 17) =>
                (true, glibc.clone().unwrap_or_default()),
            _ => (false, format!("{}; pacer Linux binary requires >= 2.17", glibc.clone().unwrap_or_else(|| "glibc unknown".into()))),
        };
        add(&mut checks, "glibc", ok, &detail, steps);
    } else if full {
        steps.skip("glibc", "not a Linux host");
    }
    let (git_ok, git_detail) = match git.as_deref().and_then(parse_version) {
        Some((major, minor)) if major > 2 || (major == 2 && minor >= 30) =>
            (true, git_raw.clone().unwrap_or_default()),
        _ => (false, format!("{} < 2.30", git_raw.clone().unwrap_or_else(|| "git missing".into()))),
    };
    add(&mut checks, "git", git_ok, &git_detail, steps);
    steps.start("setsid");
    let setsid_detail = setsid.clone().unwrap_or_else(|| "missing".into());
    add(&mut checks, "setsid", setsid.is_some(), &setsid_detail, steps);
    if !full {
        steps.start("script");
        let script = string_or_null(&tools["script"]);
        let (ok, detail) = match script.as_deref().and_then(parse_version) {
            Some((major, minor)) if major > 2 || (major == 2 && minor >= 35) =>
                (true, script.clone().unwrap_or_default()),
            _ => (false, format!("{}; requires >= 2.35 (stdin EOF issue)",
                script.clone().unwrap_or_else(|| "util-linux script missing".into()))),
        };
        add(&mut checks, "script", ok, &detail, steps);
        steps.start("tail");
        let tail = string_or_null(&tools["tail"]);
        let detail = tail.clone().unwrap_or_else(|| "tail missing".into());
        add(&mut checks, "tail", tail.is_some(), &detail, steps);
    }
    for agent in ["codex", "claude"] {
        if prepared.names.iter().any(|name| name == agent) {
            steps.start(agent);
            let value = string_or_null(&tools[agent]);
            let detail = value.clone().unwrap_or_else(|| format!("{agent} not on login PATH"));
            add(&mut checks, agent, value.is_some(), &detail, steps);
        }
    }
    steps.start("account homes");
    let mut missing = Vec::new();
    if let Some(object) = prepared.host["accounts"].as_object() {
        for account in object.keys() {
            let result = extension(&mut plugins, ctx, "pacer-ssh", "host.checkAccountHome",
                json!({"alias": prepared.alias, "account": account})).await.ok();
            if result.as_ref().is_none_or(|r| !truthy(&r["ok"])) {
                missing.push(account.clone());
            }
        }
    }
    let missing_detail = if missing.is_empty() { String::new() } else { format!("missing: {}", missing.join(", ")) };
    add(&mut checks, "account homes", missing.is_empty(), &missing_detail, steps);

    for (key, path) in &prepared.repos {
        steps.start(&format!("checkout {key}"));
        let result = extension(&mut plugins, ctx, "pacer-ssh", "host.checkConfigured",
            json!({"alias": prepared.alias, "repo": path})).await.ok().unwrap_or_default();
        let repo_facts = &result["facts"];
        let checkout_ok = truthy(&result["ok"]) && repo_facts["git"] == "1"
            && repo_key(repo_facts["origin"].as_str().unwrap_or("")).as_deref() == Some(key.as_str());
        let detail = if checkout_ok { String::new() }
            else if repo_facts["exists"] != "1" { "missing checkout".into() }
            else if repo_facts["git"] != "1" { "not a git checkout".into() }
            else { "origin mismatch".into() };
        add(&mut checks, &format!("checkout {key}"), checkout_ok, &detail, steps);
        steps.start(&format!("identity {key}"));
        let name = string_or_null(&prepared.local["name"]);
        let email = string_or_null(&prepared.local["email"]);
        let identity_ok = name.is_some() && email.is_some()
            && string_or_null(&repo_facts["name"]) == name
            && string_or_null(&repo_facts["email"]) == email;
        let detail = if identity_ok { String::new() } else { "repo-local identity does not match local repo".into() };
        add(&mut checks, &format!("identity {key}"), identity_ok, &detail, steps);
    }

    let mut accounts = std::collections::BTreeSet::new();
    if let Some(object) = prepared.strategy["runners"].as_object() {
        for runner in object.values() {
            if runner["host"].as_str() == Some(&prepared.alias)
                && runner["agent"].as_str() == Some("codex")
                && let Some(account) = runner["account"].as_str()
            {
                accounts.insert(account.to_owned());
            }
        }
    }
    for account in accounts {
        let _ = extension(&mut plugins, ctx, "pacer-remote-caller", "host.probeCodexUsage",
            json!({"alias": prepared.alias, "account": account})).await;
    }
    finish(ctx, prepared, &checks, &facts)
}

fn extension<'a>(
    plugins: &'a mut Box<dyn ExtensionCalls>,
    ctx: &'a Ctx,
    id: &'a str,
    method: &'a str,
    params: Value,
) -> FutureResult<'a> {
    plugins.call(ctx, id, method, params)
}

fn fs_read_json(path: &std::path::Path) -> Option<Map<String, Value>> {
    serde_json::from_slice::<Value>(&std::fs::read(path).ok()?)
        .ok()
        .and_then(|value| value.as_object().cloned())
}

fn json_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn string_or_null(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The first `major.minor` in a tool version text, as JS `/(\d+)\.(\d+)/` does.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let bytes = text.as_bytes();
    for start in 0..bytes.len() {
        if !bytes[start].is_ascii_digit() {
            continue;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end >= bytes.len() || bytes[end] != b'.' {
            continue;
        }
        let mut minor_end = end + 1;
        while minor_end < bytes.len() && bytes[minor_end].is_ascii_digit() {
            minor_end += 1;
        }
        if minor_end > end + 1 {
            if let (Ok(major), Ok(minor)) = (
                text[start..end].parse::<u32>(),
                text[end + 1..minor_end].parse::<u32>(),
            ) {
                return Some((major, minor));
            }
        }
    }
    None
}
