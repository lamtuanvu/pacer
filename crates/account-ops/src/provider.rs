//! `addOpencodeAccount` from the TypeScript setup owner. Never reads provider credentials.
use crate::{
    endpoint::add_runner_and_route,
    model::{ts_account, ts_runner, write_endpoint_state},
    remove::{edit_error, load_error, refuse},
};
use pacer_config::{
    config_writes::{edit, ensure_migrated},
    strategy::{StrategyError, load_strategy},
};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};

pub(crate) async fn add(ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
    let provider = p["provider"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || i > 0 && b"._-".contains(&b)
                })
        })
        .ok_or_else(|| refuse("invalid OpenCode provider id"))?;
    let model = p["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refuse("model is required"))?;
    if p.get("test").is_some_and(|v| !v.is_boolean())
        || p.get("name").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.is_empty() || s.encode_utf16().count() > 128)
        })
        || p.get("usage").is_some_and(|v| v.as_str().is_none())
    {
        return Err(refuse("invalid OpenCode account options"));
    }
    let migrated = ensure_migrated(&ctx.pacer_home).map_err(load_error)?;
    // Capture the selected document before discovery awaits, as ensureAccounts().edit does.
    let selected = pacer_config::strategy::strategy_path(&ctx.pacer_home).map_err(load_error)?;
    let before = std::fs::read(&selected.0).map_err(|e| load_error(StrategyError::Io(e)))?;
    let s = load_strategy(&ctx.pacer_home).map_err(load_error)?;
    let base = regex::Regex::new("[^a-z0-9-]+")
        .map_err(|e| refuse(e.to_string()))?
        .replace_all(provider, "-")
        .trim_matches('-')
        .to_owned();
    let base = if base.is_empty() {
        "opencode".into()
    } else {
        base
    };
    let mut suggested = base.clone();
    let mut n = 2;
    while s["accounts"].get(&suggested).is_some() {
        suggested = format!("{base}-{n}");
        n += 1;
    }
    let name = p["name"].as_str().unwrap_or(&suggested);
    if !crate::js::account_name(name) {
        return Err(refuse("invalid account name"));
    }
    let existing = &s["accounts"][name];
    let orphan = existing["source"] == "opencode"
        && existing["provider"] == provider
        && !s["runners"].as_object().is_some_and(|r| {
            r.values()
                .any(|r| r["agent"] == "opencode" && r["account"] == name)
        });
    if !existing.is_null() && !orphan {
        return Err(refuse(format!(
            "account {name} already exists; use pacer account edit {name}"
        )));
    }
    let process = crate::net::process_for(ctx);
    let signed = pacer_models::signed_in_providers(&process).await;
    let configured = pacer_models::config_providers(
        &ctx.home,
        ctx.env.get("XDG_CONFIG_HOME").map(String::as_str),
    );
    if !configured.iter().any(|(id, _)| id == provider)
        && signed
            .as_ref()
            .is_some_and(|ss| !ss.iter().any(|(id, _)| id == provider))
    {
        return Err(refuse(format!(
            "OpenCode is not signed in to {provider}; run opencode auth login --standalone {provider}"
        )));
    }
    let cap = p
        .get("cap_usd")
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| refuse("cap_usd must be a positive number"))
        })
        .transpose()?;
    let catalog = pacer_endpoints::catalog::read_cached(ctx);
    let entry = catalog.as_ref().and_then(|c| c.providers.get(provider));
    let quota = matches!(
        provider,
        "coding-plan" | "byteplus-coding-plan" | "volcengine-coding-plan"
    );
    let models = entry
        .and_then(|p| p["models"].as_array())
        .cloned()
        .unwrap_or_default();
    let priced: Vec<_> = models
        .iter()
        .filter(|m| !m["costIn"].is_null() || !m["costOut"].is_null())
        .collect();
    let free = !priced.is_empty()
        && priced.iter().all(|m| {
            ["costIn", "costOut"]
                .iter()
                .all(|key| m[*key].as_f64().unwrap_or(0.0) == 0.0)
        });
    let default = if quota || provider.ends_with("-coding-plan") || free {
        "quota"
    } else {
        "metered"
    };
    let usage = p["usage"].as_str().unwrap_or(default);
    if !["quota", "metered", "unmetered"].contains(&usage) {
        return Err(refuse("usage must be quota, metered or unmetered"));
    }
    if cap.is_some() && usage != "metered" {
        return Err(refuse(format!(
            "A weekly dollar cap applies only to metered usage; {provider} is {usage}."
        )));
    }
    let mut account =
        json!({"kind":"endpoint","source":"opencode","provider":provider,"usage":usage});
    if let Some(cap) = cap {
        account["budget"] = json!({"weekly_usd":cap});
    }
    if usage == "quota" && quota {
        account["quota_source"] = json!("arkcli");
    }
    let prefix = format!("{provider}/");
    let qualified = if model.starts_with(&prefix) {
        let listed = match pacer_models::run_models(&process, pacer_models::TIMEOUT).await {
            Some(bytes) => Some(pacer_models::model_ids(&bytes, provider)),
            None => catalog
                .as_ref()
                .and_then(|c| c.providers.get(provider))
                .map(|_| {
                    models
                        .iter()
                        .filter_map(|m| m["id"].as_str().map(str::to_owned))
                        .collect()
                }),
        };
        if listed.is_some_and(|ids| ids.iter().any(|id| id == model)) {
            format!("{prefix}{model}")
        } else {
            model.to_owned()
        }
    } else {
        format!("{prefix}{model}")
    };
    let id = format!("opencode#{name}");
    let diff = edit(&ctx.pacer_home, |doc, current| {
        if pacer_config::strategy::strategy_path(&ctx.pacer_home)
            .ok()
            .as_ref()
            != Some(&selected)
            || std::fs::read(&selected.0).ok().as_ref() != Some(&before)
        {
            return Err(StrategyError::Other(crate::SETTINGS_CONFLICT.into()));
        }
        if orphan {
            doc.set_in(&[json!("accounts"), json!(name)], &account)
        } else {
            doc.add_mapping_entry("accounts", name, &account)
        }
        .map_err(|e| StrategyError::Other(e.to_string()))?;
        add_runner_and_route(doc, current, &id, &qualified)
            .map_err(|e| StrategyError::Other(e.to_string()))
    })
    .map_err(edit_error)?;
    write_endpoint_state(ctx, name, json!({"state":"not_tested"})).map_err(refuse)?;
    let state = if p["test"] != false {
        crate::net::test_endpoint(ctx, name).await?
    } else {
        crate::model::read_endpoint_state(ctx, name).map_err(refuse)?
    };
    let updated = load_strategy(&ctx.pacer_home).map_err(load_error)?;
    let mut result = state;
    result["account"] = Value::Object(ts_account(&updated["accounts"][name]));
    result["runner"] = ts_runner(&updated["runners"][&id]);
    result["diff"] = json!(diff);
    if let Some(m) = migrated {
        result["migrated"] = m;
    }
    Ok(result)
}
