//! `account.list` and `account.signin` from `list` and `signin` in
//! `src/core/accounts.ts`.
//!
//! Rust composes every `account.list` row: the account fields, runners, the
//! lock, the folder, `runnable`, `usageCheck`, the sign-in command and the email
//! redaction. The Core bridge supplies only the reads that need the TypeScript
//! plugin host, the Orca CLI or login probes: the Orca label, the sign-in state,
//! the usage reading and the endpoint row, with the strategy text they were read
//! against. `account.signin` refuses natively. With the core off it also plans the terminal open
//! (the login or an interactive flow); with the core running, opening the login forwards.
use crate::{
    authorize, forwarded,
    js::{keys, prototype_key, utf16_len},
    model::{account_folder, path_text, ts_account},
    params, strategy_loads,
};
use pacer_config::strategy::{load_strategy, parse_strategy};
use pacer_config::usage_refresh::refresh_capability;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::Path};

const TARGETS: &[&str] = &["auto", "orca", "terminal", "tmux"];

/// `account.list` composes its rows over the list parts, and `account.add` of a Claude or
/// Codex account replies with one of those rows.
pub fn needs_account_list_bridge(op: &str) -> bool {
    matches!(op, "account.list" | "account.add")
}

/// TypeScript reports Zod issues in its own words.
pub(crate) fn list_stays_forwarded(_ctx: &Ctx, params: &Value) -> bool {
    params::object(params).is_none()
}

/// Reached only when the caller has no account-list bridge.
pub fn account_list_stub(ctx: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        Err(CoreError::new(
            Code::Unavailable,
            "account list bridge unavailable",
        ))
    })
}

/// `accounts.list` over the bridge parts
/// `{strategy: {path, name, text}, accounts: [{name, label?, signedIn, usageReading, usageState?, diagnostics?, endpoint}]}`.
///
/// TypeScript reads every part against one strategy load. Rust parses that
/// same strategy text rather than its own read of the file, so a concurrent
/// edit cannot pair one snapshot's account with another snapshot's parts.
pub async fn account_list(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    params::object(&params).ok_or_else(forwarded)?;
    let parts = parts.await?;
    let snapshot = &parts["strategy"];
    let (Some(path), Some(name), Some(text)) = (
        snapshot["path"].as_str(),
        snapshot["name"].as_str(),
        snapshot["text"].as_str(),
    ) else {
        return Err(invalid_parts());
    };
    let s = parse_strategy(text, Path::new(path), name)?;
    let parts = parts["accounts"].as_array().ok_or_else(invalid_parts)?;
    let accounts = s["accounts"].as_object().cloned().unwrap_or_default();
    if parts.len() != accounts.len() {
        return Err(invalid_parts());
    }
    let rows = keys(&accounts)
        .into_iter()
        .map(|name| {
            let part = parts
                .iter()
                .find(|p| p["name"] == name.as_str())
                .ok_or_else(invalid_parts)?;
            Ok(row(ctx, &s, &accounts[name], part))
        })
        .collect::<Result<Vec<_>, CoreError>>()?;
    Ok(Value::Array(rows))
}

fn invalid_parts() -> CoreError {
    CoreError::new(Code::Unavailable, "invalid account list bridge response")
}

fn row(ctx: &Ctx, s: &Value, account: &Value, part: &Value) -> Value {
    let name = account["name"].as_str().unwrap_or("");
    let kind = account["kind"].as_str().unwrap_or("");
    let mut runners: Vec<String> = s["runners"]
        .as_object()
        .into_iter()
        .flat_map(|runners| runners.values())
        .filter(|r| r["account"] == name)
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    runners.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let folder = account_folder(ctx, account);
    let mut row = ts_account(account);
    row.insert(
        "label".into(),
        json!(part["label"].as_str().unwrap_or(name)),
    );
    row.insert(
        "folder".into(),
        folder
            .as_deref()
            .map_or(Value::Null, |f| json!(path_text(f))),
    );
    row.insert("runners".into(), json!(runners));
    row.insert("executors".into(), json!(runners));
    if s["planner"]["account"] == name {
        row.insert("locked".into(), json!("Planner — can't remove"));
    } else if !runners.is_empty() {
        row.insert(
            "locked".into(),
            json!(format!("In use by {} executor(s)", runners.len())),
        );
    }
    let signed_in = match &part["signedIn"] {
        Value::Bool(b) => Value::Bool(*b),
        _ => Value::Null,
    };
    row.insert("signedIn".into(), signed_in.clone());
    row.insert("usageCheck".into(), usage_check(s, account));
    row.insert(
        "runnable".into(),
        json!(account["source"] != "orca" || folder.is_some()),
    );
    row.insert("usageReading".into(), part["usageReading"].clone());
    // The usage record and raw readings pass through exactly as TypeScript computed them;
    // Rust never re-derives a figure, verdict or freshness (ADR 0030).
    if let Some(usage) = part.get("usageState") {
        row.insert("usageState".into(), usage.clone());
    }
    if let Some(diagnostics) = part.get("diagnostics") {
        row.insert("diagnostics".into(), diagnostics.clone());
    }
    for (key, value) in part["endpoint"].as_object().into_iter().flatten() {
        row.insert(key.clone(), value.clone());
    }
    if matches!(kind, "claude" | "codex") && signed_in == false {
        let codex = kind == "codex";
        let folder =
            folder.unwrap_or_else(|| ctx.home.join(if codex { ".codex" } else { ".claude" }));
        let command = format!(
            "{}={} {}",
            if codex {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            },
            shq(&path_text(&folder)),
            if codex {
                "codex login"
            } else {
                "claude\n# Then run /login to sign in."
            },
        );
        row.insert("signin_command".into(), json!(command));
    }
    // Runner ids are validated identifiers; their @host suffix is not an email.
    let Value::Object(mut row) = public_value(Value::Object(row)) else {
        unreachable!("public_value keeps objects");
    };
    row.insert("runners".into(), json!(runners));
    row.insert("executors".into(), json!(runners));
    Value::Object(row)
}

/// Metered spend is read per model; an account no model points at has nothing to read.
pub(crate) const METERED_WITHOUT_MODEL: &str =
    "No executor on this account has a model yet, so it has no spend to check.";

/// `accountUsageCapability`'s metered-without-model case.
pub(crate) fn metered_without_model(s: &Value, name: &str, account: &Value) -> bool {
    let has_model = |v: &Value| v.as_str().is_some_and(|m| !m.is_empty());
    let mut runners = s["runners"]
        .as_object()
        .into_iter()
        .flat_map(|runners| runners.values())
        .filter(|r| r["account"] == name)
        .peekable();
    // Spend is read per runner model: none, or one runner without a model, leaves nothing to read.
    account["usage"] == "metered"
        && !has_model(&account["model"])
        && (runners.peek().is_none() || runners.any(|r| !has_model(&r["model"])))
}

/// `accountUsageCapability`.
fn usage_check(s: &Value, account: &Value) -> Value {
    let (action, consent, description) = if account["usage"] == "unmetered" {
        (
            "unmetered",
            false,
            "Unmetered. This account has no quota to check.",
        )
    } else if account["kind"] == "claude" && account["usage"] == "quota" {
        (
            "probe",
            true,
            "Runs a small Claude Code task using this account’s quota to collect new usage telemetry.",
        )
    } else if metered_without_model(s, account["name"].as_str().unwrap_or(""), account) {
        ("unsupported", false, METERED_WITHOUT_MODEL)
    } else if refresh_capability(account) != "unavailable" {
        (
            "refresh",
            false,
            "Reads the provider’s available usage source. Old observations remain historical.",
        )
    } else {
        (
            "unsupported",
            false,
            "Only limit hits are observable for this account. A current quota balance is unavailable.",
        )
    };
    json!({"action": action, "consentRequired": consent, "description": description})
}

/// `publicValue`: Orca ids, labels and resolved folder paths may contain an account email.
fn public_value(value: Value) -> Value {
    match value {
        Value::String(s) if s.contains('@') => json!("[redacted]"),
        Value::Array(items) => Value::Array(items.into_iter().map(public_value).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, public_value(v)))
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

/// `shq`.
pub(crate) fn shq(s: &str) -> String {
    let plain = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_/.:=@%+-".contains(&b));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// A canonical RFC 9562 UUID that `z.uuid()` accepts.
fn uuid(v: &Value) -> bool {
    let Some(s) = v.as_str() else { return false };
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
        && (b'1'..=b'8').contains(&b[14])
        && b"89abAB".contains(&b[19])
}

/// The first `account.signin` branch, `{name, target?, request_id?}`. Zod strips unknown keys
/// and takes the first union branch that parses, so a stray `interactive` beside a valid name is
/// a plain sign-in. Returns the name.
fn signin_params(params: &Value) -> Option<String> {
    signin_branch(params).map(|b| b.name)
}

struct SigninBranch {
    name: String,
    target: Option<String>,
}

fn signin_branch(params: &Value) -> Option<SigninBranch> {
    let p = params::object(params)?;
    let name = params::id(p.get("name")?)?;
    let target = match p.get("target") {
        None => None,
        Some(t) => Some(t.as_str().filter(|t| TARGETS.contains(t))?.to_owned()),
    };
    p.get("request_id").is_none_or(uuid).then(|| SigninBranch {
        name: name.to_owned(),
        target,
    })
}

/// The second branch, `{interactive, worktree?, request_id?}`: the words after `pacer`.
fn interactive_branch(params: &Value) -> Option<(&'static [&'static str], Option<String>)> {
    let p = params::object(params)?;
    let words: &'static [&'static str] = match p.get("interactive")?.as_str()? {
        "account-add" => &["account", "add"],
        "account-add-orca" => &["account", "add", "--orca"],
        "runner-add" => &["runner", "add"],
        "init" => &["init"],
        _ => return None,
    };
    let worktree = match p.get("worktree") {
        None => None,
        Some(w) => Some(
            w.as_str()
                .filter(|w| (1..=4096).contains(&utf16_len(w)))?
                .to_owned(),
        ),
    };
    p.get("request_id")
        .is_none_or(uuid)
        .then_some((words, worktree))
}

/// `accounts.signin` before it opens the login terminal.
pub(crate) fn signin_refusal(ctx: &Ctx, params: &Value) -> Option<CoreError> {
    let name = signin_params(params)?;
    if prototype_key(&name) || !strategy_loads(ctx) {
        return None;
    }
    let s = load_strategy(&ctx.pacer_home).ok()?;
    let Some(account) = s["accounts"].get(&name) else {
        return Some(CoreError::new(
            Code::InvalidInput,
            format!("unknown account: {name}"),
        ));
    };
    if !matches!(account["kind"].as_str(), Some("claude" | "codex")) {
        return Some(CoreError::new(
            Code::NotAllowed,
            format!("account {name} has no supported login"),
        ));
    }
    (account["source"] == "orca" && account_folder(ctx, account).is_none())
        .then(|| CoreError::new(Code::NotAllowed, "Orca account folder not found"))
}

/// Where the login terminal opens: the TypeScript `target` choices the opener serves. `orca` is
/// not part of this build, so it never opens (the reply is the command text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigninTarget {
    Auto,
    Terminal,
    Tmux,
}

/// What to run in a terminal, as `openInTerminal` receives it: the login's argv and environment
/// or, with `pacer_prefix`, the words after the pacer command of an interactive flow.
pub struct SigninOpen {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub title: String,
    pub target: SigninTarget,
    pub worktree: Option<String>,
    pub request_id: Option<String>,
    pub pacer_prefix: bool,
}

/// What a native `account.signin` does. `open` is the terminal to open (the reply is then the
/// opener's); without it `reply` is the answer (`{opened: false, target: "none", command}`).
/// `account` is the account whose usage the caller refreshes (none for an interactive flow).
pub struct SigninPlan {
    pub account: Option<String>,
    pub reply: Value,
    pub open: Option<SigninOpen>,
}

/// `signin` and its interactive form: the refusals, then what to open. The login folder reaches
/// the terminal as an environment variable. Nothing is run here.
pub fn account_signin_plan(ctx: &Ctx, params: &Value) -> Result<SigninPlan, CoreError> {
    authorize(ctx)?;
    let Some(branch) = signin_branch(params) else {
        return interactive_plan(params);
    };
    let name = branch.name;
    if prototype_key(&name) {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("unknown account: {name}"),
        ));
    }
    let s = load_strategy(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, format!("strategy: {e}")))?;
    if let Some(refusal) = signin_refusal(ctx, params) {
        return Err(refusal);
    }
    let account = &s["accounts"][&name];
    if account.is_null() {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("unknown account: {name}"),
        ));
    }
    let codex = account["kind"] == "codex";
    let folder = account_folder(ctx, account)
        .unwrap_or_else(|| ctx.home.join(if codex { ".codex" } else { ".claude" }));
    let variable = if codex {
        "CODEX_HOME"
    } else {
        "CLAUDE_CONFIG_DIR"
    };
    let argv: Vec<String> = if codex {
        vec!["codex".into(), "login".into()]
    } else {
        vec!["claude".into()]
    };
    let command = format!(
        "{variable}={} {}",
        shq(&path_text(&folder)),
        if codex { "codex login" } else { "claude" },
    );
    let target = match branch.target.as_deref() {
        None | Some("auto") => Some(SigninTarget::Auto),
        Some("terminal") => Some(SigninTarget::Terminal),
        Some("tmux") => Some(SigninTarget::Tmux),
        _ => None,
    };
    Ok(SigninPlan {
        account: Some(name.clone()),
        reply: json!({"opened": false, "target": "none", "command": command}),
        open: target.map(|target| SigninOpen {
            argv,
            env: BTreeMap::from([(variable.to_owned(), path_text(&folder))]),
            title: format!("Sign in to {name}"),
            target,
            worktree: None,
            request_id: params["request_id"].as_str().map(str::to_owned),
            pacer_prefix: false,
        }),
    })
}

/// The `{interactive}` branch: `pacer account add`, `runner add` or `init` in a terminal. An
/// Orca link is refused like `runner.add`'s: the build has no Orca backend.
fn interactive_plan(params: &Value) -> Result<SigninPlan, CoreError> {
    let Some((words, worktree)) = interactive_branch(params) else {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid account.signin parameters",
        ));
    };
    if words.contains(&"--orca") {
        return Err(CoreError::new(Code::NotAllowed, crate::ORCA_REFUSAL));
    }
    Ok(SigninPlan {
        account: None,
        reply: Value::Null,
        open: Some(SigninOpen {
            argv: words.iter().map(|w| (*w).to_owned()).collect(),
            env: BTreeMap::new(),
            title: "pacer settings".into(),
            target: SigninTarget::Auto,
            worktree,
            request_id: params["request_id"].as_str().map(str::to_owned),
            pacer_prefix: true,
        }),
    })
}

/// Reached only for the native refusals; opening the login forwards.
pub fn account_signin_stub(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        Err(signin_refusal(ctx, &params).unwrap_or_else(forwarded))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "account_list_ops/tests.rs"]
mod tests;
