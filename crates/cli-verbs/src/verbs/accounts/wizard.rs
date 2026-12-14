//! Interactive account and endpoint setup; operations own discovery and every write.
use super::{endpoint_message, size};
use crate::{
    error::CliError,
    invocation::Invocation,
    verbs::{prompt, s2::*},
};
use serde_json::{Value, json};

fn ask(inv: &mut Invocation<'_>, q: &str) -> Result<String, CliError> {
    prompt::ask(inv, q, "account/runner setup")
}
fn name_valid(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes()[0] != b'-'
}
fn name(inv: &mut Invocation<'_>, suggested: Option<&str>) -> Result<String, CliError> {
    let s = strategy(inv)?;
    loop {
        let q = suggested.map_or("Name (lowercase, e.g. terastorai)".into(), |s| {
            format!("Name [{s}]")
        });
        let entered = ask(inv, &q)?;
        let value = if entered.is_empty() {
            suggested.unwrap_or("").to_owned()
        } else {
            entered
        };
        if !name_valid(&value) {
            inv.io.line(
                "Use lowercase letters, digits and hyphens, starting with a letter or digit.",
            );
        } else if s["accounts"].get(&value).is_some() {
            inv.io.line(&format!(
                "Account {value} already exists; use pacer account edit {value} to change it."
            ));
        } else {
            return Ok(value);
        }
    }
}
pub(super) fn account(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    check_flags(inv, &[])?;
    let kind = loop {
        let answer = ask(
            inv,
            "What do you want to add? 1. Claude Code account  2. Codex account  3. Model endpoint (OpenCode)",
        )?;
        match answer.as_str() {
            "1" | "claude" => break "claude",
            "2" | "codex" => break "codex",
            "3" | "endpoint" => return picker(inv),
            _ => inv.io.line("Choose 1, 2 or 3."),
        }
    };
    let name = name(inv, None)?;
    inv.args.positionals = vec!["add".into(), kind.into(), name];
    super::run(inv)
}
fn number(inv: &mut Invocation<'_>, count: usize) -> Result<usize, CliError> {
    loop {
        if let Ok(n) = ask(inv, "")?.parse::<usize>()
            && n > 0
            && n <= count
        {
            return Ok(n - 1);
        }
        inv.io.line("Choose a number from the list.");
    }
}
fn usage_label(u: &Value) -> String {
    match text(u, "usage") {
        "unmetered" => "unmetered · free".into(),
        "quota" => format!(
            "quota{}",
            u["quota_source"]
                .as_str()
                .map(|s| format!(" · {s}"))
                .unwrap_or_default()
        ),
        _ => format!(
            "metered · prices {}",
            if u["known"] == true {
                "known"
            } else {
                "unknown"
            }
        ),
    }
}
fn candidate_label(c: &Value) -> String {
    let label = if c["group"] == "local" {
        let url = text(c, "base_url")
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches("/v1");
        let n = c["models"].as_u64().unwrap_or(0);
        format!(
            "{} ({url})   {n} {} · free",
            text(c, "name"),
            if n == 1 { "model" } else { "models" }
        )
    } else {
        format!("{}  {}", text(c, "name"), usage_label(&c["usage"]))
    };
    format!(
        "{label}{}",
        c["added"]
            .as_str()
            .map(|s| format!(" · added as {s}"))
            .unwrap_or_default()
    )
}
fn picker(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.line("Looking for models you can use…");
    inv.io.flush();
    let d = inv.call("executor.setup.candidates", json!({}))?;
    for n in list(&d["notes"]) {
        if let Some(s) = n.as_str() {
            inv.io.line(s);
        }
    }
    let candidates = list(&d["candidates"]);
    loop {
        let mut items = Vec::new();
        for (group, header) in [
            ("signed_in", "Already signed in to OpenCode"),
            ("local", "Running on this machine"),
        ] {
            let entries: Vec<_> = candidates.iter().filter(|c| c["group"] == group).collect();
            if !entries.is_empty() {
                inv.io.line(&format!("  {header}"));
            }
            for c in entries {
                items.push(c.clone());
                inv.io
                    .line(&format!("    {}. {}", items.len(), candidate_label(c)));
            }
        }
        let catalog: Vec<_> = candidates
            .iter()
            .filter(|c| c["group"] == "catalog")
            .cloned()
            .collect();
        if !catalog.is_empty() {
            items.push(json!({"search":true}));
            inv.io
                .line("  Connect a provider (OpenCode stores the key)");
            inv.io.line(&format!(
                "    {}. Search {} providers…      e.g. deepseek, byteplus, zhipu",
                items.len(),
                catalog.len()
            ));
        }
        inv.io
            .line(&format!("  {}. Enter a URL yourself", items.len() + 1));
        let n = number(inv, items.len() + 1)?;
        if n == items.len() {
            let name = name(inv, None)?;
            return endpoint(inv, &name, false);
        }
        let mut c = items[n].clone();
        if c["search"] == true {
            let query = ask(inv, "Search providers (e.g. deepseek)")?.to_lowercase();
            let matches: Vec<_> = catalog
                .iter()
                .filter(|c| {
                    text(c, "provider").to_lowercase().contains(&query)
                        || text(c, "name").to_lowercase().contains(&query)
                })
                .take(10)
                .collect();
            if matches.is_empty() {
                inv.io.line("No matching providers.");
                continue;
            }
            for (i, c) in matches.iter().enumerate() {
                inv.io.line(&format!("{}. {}", i + 1, candidate_label(c)));
            }
            c = matches[number(inv, matches.len())?].clone();
            if c["added"].as_str().is_none() {
                let provider = text(&c, "provider");
                // The native setup operation returns a headless command; the CLI owns its
                // terminal handoff, just as it owns Claude/Codex login. Never run command text.
                let r = inv.call("executor.setup.connect", json!({"provider":provider}))?;
                if r["connected"] != true {
                    inv.io.flush();
                    let status = std::process::Command::new("opencode")
                        .args(["auth", "login", "--standalone", provider])
                        .env_clear()
                        .envs(&inv.env.vars)
                        .status()
                        .map_err(|e| CliError::invalid(e.to_string()))?;
                    if !status.success() {
                        inv.io.line(&format!(
                            "OpenCode did not finish signing in to {provider}."
                        ));
                        continue;
                    }
                }
                let signed = inv.call("executor.setup.candidates", json!({}))?;
                if !list(&signed["candidates"]).iter().any(|entry| {
                    entry["provider"] == c["provider"] && entry["group"] == "signed_in"
                }) {
                    inv.io.line(&format!(
                        "OpenCode did not finish signing in to {}.",
                        text(&c, "provider")
                    ));
                    continue;
                }
                c["group"] = json!("signed_in");
            }
        }
        if let Some(added) = c["added"].as_str() {
            inv.io.line(&format!(
                "Already added as {added}; use pacer account edit {added}"
            ));
            continue;
        }
        return provider(inv, &c);
    }
}
fn model_facts(m: &Value) -> String {
    let mut s = format!(
        "{}, {}K context",
        if m["tools"] == true {
            "tools"
        } else {
            "no tools"
        },
        (m["context"].as_f64().unwrap_or(128000.0) / 1000.0).round()
    );
    if let (Some(a), Some(b)) = (m["costIn"].as_f64(), m["costOut"].as_f64()) {
        s.push_str(&format!(", ${a}/${b} per M"));
    }
    s
}
fn pick_model(inv: &mut Invocation<'_>, result: &Value) -> Result<Value, CliError> {
    let mut pick = result["pick"].clone();
    if pick.is_null() {
        inv.io.line(result["note"].as_str().unwrap_or("No model here can run an executor, so there is nothing to recommend. Enter a model id."));
        loop {
            let id = ask(inv, "Model id")?;
            if !id.is_empty() {
                return Ok(
                    json!({"id":id,"context":128000,"output":16000,"tools":true,"costIn":null,"costOut":null}),
                );
            }
            inv.io.line("A model id is required.");
        }
    }
    let mut rest = list(&result["rest"]);
    loop {
        let answer = ask(
            inv,
            &format!(
                "Model: {} ({})  [Enter to accept, / to search {} others]",
                text(&pick, "id"),
                model_facts(&pick),
                rest.len()
            ),
        )?;
        if answer.is_empty() {
            return Ok(pick);
        }
        if answer != "/" {
            inv.io.line("Press Enter to accept, or / to search.");
            continue;
        }
        let query = ask(inv, "Search models")?.to_lowercase();
        let all: Vec<_> = std::iter::once(pick.clone()).chain(rest).collect();
        let matches: Vec<_> = all
            .iter()
            .filter(|m| {
                text(m, "id").to_lowercase().contains(&query)
                    || text(m, "name").to_lowercase().contains(&query)
            })
            .collect();
        if matches.is_empty() {
            inv.io.line("No matching models.");
            rest = all.into_iter().filter(|m| m["id"] != pick["id"]).collect();
            continue;
        }
        for (i, m) in matches.iter().enumerate() {
            inv.io.line(&format!(
                "{}. {}{}",
                i + 1,
                text(m, "id"),
                m["name"]
                    .as_str()
                    .filter(|s| *s != text(m, "id"))
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default()
            ));
        }
        pick = matches[number(inv, matches.len())?].clone();
        rest = all.into_iter().filter(|m| m["id"] != pick["id"]).collect();
    }
}
fn provider(inv: &mut Invocation<'_>, c: &Value) -> Result<i32, CliError> {
    let provider = text(c, "provider");
    let r = inv.call("executor.setup.models", json!({"provider":provider,"group":c["group"],"base_url":c.get("base_url").cloned().unwrap_or(json!(""))}))?;
    let pick = pick_model(inv, &r)?;
    let usage = if r["usage"]["known"] == true {
        text(&r["usage"], "usage").to_owned()
    } else {
        loop {
            let a = ask(
                inv,
                "Usage — quota (a plan with limits), metered (pay per token), unmetered (free/local) [metered]",
            )?;
            let a = if a.is_empty() { "metered".into() } else { a };
            if ["quota", "metered", "unmetered"].contains(&a.as_str()) {
                break a;
            }
            inv.io.line("Usage must be quota, metered or unmetered.");
        }
    };
    let mut cap = None;
    if usage == "metered" {
        loop {
            let a = ask(inv, "Weekly spend cap in $ (Enter for no cap)")?;
            if a.is_empty() {
                break;
            }
            if let Ok(n) = a.trim_start_matches('$').parse::<f64>()
                && n.is_finite()
                && n > 0.0
            {
                cap = Some(n);
                break;
            }
            inv.io
                .line("Enter a positive dollar amount, for example 10, or leave it blank.");
        }
    }
    let s = strategy(inv)?;
    let suggested: String = provider
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let suggested = suggested.trim_matches('-');
    let mut suggested = if suggested.is_empty() {
        "endpoint".into()
    } else {
        suggested.to_owned()
    };
    let stem = suggested.clone();
    let mut n = 2;
    while s["accounts"].get(&suggested).is_some() {
        suggested = format!("{stem}-{n}");
        n += 1;
    }
    let name = name(inv, Some(&suggested))?;
    let test = !matches!(
        ask(
            inv,
            "Test with a short task now? Uses about 2K tokens. [Y/n]"
        )?
        .to_ascii_lowercase()
        .as_str(),
        "n" | "no"
    );
    let mut p = if c["group"] == "local" {
        json!({"name":name,"kind":"endpoint","base_url":c["base_url"],"key_source":"none","models":[pick],"usage":"unmetered","test":test})
    } else {
        json!({"name":name,"kind":"endpoint","source":"opencode","provider":provider,"model":pick["id"],"usage":usage,"test":test})
    };
    if let Some(n) = cap {
        p["cap_usd"] = json!(n);
    }
    let result = inv.call("account.add", p)?;
    let mut shown = endpoint_message(&name, &result, true);
    if c["group"] != "local" {
        shown = shown.replace(
            &format!("opencode#{name}"),
            &format!(
                "opencode#{name} ({provider}/{}){}",
                text(&pick, "id"),
                cap.map(|n| format!(" · cap ${n}/week")).unwrap_or_default()
            ),
        );
    }
    inv.io.line(&shown);
    Ok(0)
}
fn usable(id: &str) -> bool {
    let s = id.to_ascii_lowercase();
    ![
        "embed",
        "image",
        "tts",
        "whisper",
        "vision",
        "rerank",
        "moderation",
        "speech",
        "audio",
        "video",
    ]
    .iter()
    .any(|word| s.contains(word))
}
pub(super) fn choose_models(
    inv: &mut Invocation<'_>,
    result: &Value,
) -> Result<Vec<Value>, CliError> {
    let models = list(&result["models"]);
    let shown: Vec<_> = models
        .iter()
        .filter(|m| usable(text(m, "id")))
        .cloned()
        .collect();
    let mut selected = Vec::new();
    if result["listed"] == true && !shown.is_empty() {
        let hidden = models.len() - shown.len();
        if hidden > 0 {
            inv.io.line(&format!(
                "Hid {hidden} {} that cannot run an executor (embeddings, images or speech).",
                if hidden == 1 { "model" } else { "models" }
            ));
        }
        for (i, m) in shown.iter().enumerate() {
            inv.io.line(&format!(
                "{}. {}{}",
                i + 1,
                text(m, "id"),
                m["context"]
                    .as_u64()
                    .filter(|n| *n != 0)
                    .map(|n| format!(" · {n} context"))
                    .unwrap_or_default()
            ));
        }
        loop {
            let answer = ask(inv, "Models to use (e.g. 1,3)")?;
            let numbers: Option<Vec<usize>> = answer
                .split(',')
                .map(|s| {
                    s.trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n > 0 && *n <= shown.len())
                })
                .collect();
            if let Some(numbers) = numbers {
                for n in numbers {
                    if !selected
                        .iter()
                        .any(|m: &Value| m["id"] == shown[n - 1]["id"])
                    {
                        selected.push(shown[n - 1].clone());
                    }
                }
                break;
            }
            inv.io.line("Choose model numbers from the list.");
        }
    } else {
        inv.io.line(if result["listed"] != true {
            text(result, "detail")
        } else if models.is_empty() {
            "This endpoint doesn't list models. Enter model ids."
        } else {
            "None of this endpoint's models can run an executor. Enter model ids."
        });
        for id in ask(inv, "Model ids (comma separated)")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !selected.iter().any(|m: &Value| m["id"] == id) {
                selected.push(json!({"id":id}));
            }
        }
        if selected.is_empty() {
            return Err(CliError::invalid("at least one model id is required"));
        }
    }
    let (mut context, mut output) = (128000, 16000);
    if selected
        .iter()
        .any(|m| m["context"].as_u64().unwrap_or(0) == 0 || m["output"].as_u64().unwrap_or(0) == 0)
    {
        loop {
            let c = ask(inv, "Context size (default 128K)")?;
            let o = ask(inv, "Output size (default 16K)")?;
            match (
                size((!c.is_empty()).then_some(c.as_str()), 128000),
                size((!o.is_empty()).then_some(o.as_str()), 16000),
            ) {
                (Ok(c), Ok(o)) => {
                    context = c;
                    output = o;
                    break;
                }
                _ => inv.io.line("Model limits must be positive integers."),
            }
        }
    }
    Ok(selected
        .into_iter()
        .map(|mut m| {
            if m["context"].is_null() {
                m["context"] = json!(context);
            }
            if m["output"].is_null() {
                m["output"] = json!(output);
            }
            if m["tools"].is_null() {
                m["tools"] = json!(true);
            }
            m
        })
        .collect())
}
fn key(
    inv: &mut Invocation<'_>,
    current: &Value,
    source: &mut String,
    source_asked: &mut bool,
) -> Result<Option<String>, CliError> {
    if !*source_asked || source == "none" || source.starts_with("env:") {
        let fallback =
            current["connection"]["key"]
                .as_str()
                .unwrap_or(if cfg!(target_os = "macos") {
                    "keychain"
                } else {
                    "file"
                });
        loop {
            let a = ask(
                inv,
                &format!("Key storage (keychain, file, env:VAR, none) [{fallback}]"),
            )?;
            let a = if a.is_empty() { fallback.to_owned() } else { a };
            let env = a.strip_prefix("env:").is_some_and(|s| {
                !s.is_empty()
                    && s.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || i > 0 && b.is_ascii_digit()
                    })
            });
            if !["keychain", "file", "none"].contains(&a.as_str()) && !env {
                inv.io
                    .line("Key storage must be keychain, file, env:VAR or none.");
                continue;
            }
            if a == "keychain" && !cfg!(target_os = "macos") {
                inv.io.line(
                    "Keychain storage is only available on macOS; choose file, env:VAR or none.",
                );
                continue;
            }
            *source = a;
            break;
        }
        *source_asked = true;
        if let Some(var) = source.strip_prefix("env:") {
            if inv.env.vars.get(var).is_none_or(String::is_empty) {
                inv.io.line(&format!("Note: {var} is not set in pacer's environment; the endpoint will show Key missing until it is."));
            }
            return Ok(None);
        }
        if source == "none" {
            return Ok(None);
        }
    }
    let value = prompt::secret(inv)?;
    if value.is_empty() {
        *source = "none".into();
        return Ok(None);
    }
    inv.secrets.push(value.clone());
    Ok(Some(value))
}
pub(super) fn endpoint(
    inv: &mut Invocation<'_>,
    name: &str,
    editing: bool,
) -> Result<i32, CliError> {
    let s = strategy(inv)?;
    let current = &s["accounts"][name];
    if !name_valid(name) {
        return Err(CliError::invalid("invalid endpoint name"));
    }
    if !editing && !current.is_null() {
        return Err(CliError::invalid(format!(
            "account {name} already exists; use pacer account edit {name}"
        )));
    }
    if editing && current["kind"] != "endpoint" {
        return Err(CliError::invalid("an endpoint account is required"));
    }
    let adopting = editing && !current["connection"].is_object();
    if adopting {
        let model = s["runners"]
            .as_object()
            .and_then(|rs| {
                rs.values()
                    .find(|r| r["account"] == name && r["agent"] == "opencode")
            })
            .and_then(|r| r["model"].as_str())
            .or_else(|| current["model"].as_str())
            .unwrap_or("");
        inv.io.line(&format!(
            "External OpenCode provider: {}",
            model.split('/').next().unwrap_or("")
        ));
        if !matches!(
            ask(inv, "Adopt this provider? [y/N]")?
                .to_ascii_lowercase()
                .as_str(),
            "y" | "yes"
        ) {
            return Err(CliError::invalid("adoption cancelled"));
        }
    }
    let mut base = text(&current["connection"], "base_url").to_owned();
    let mut source = String::new();
    let mut source_asked = false;
    let mut secret = None;
    let mut key_asked = false;
    let models = if adopting {
        secret = key(inv, current, &mut source, &mut source_asked)?;
        None
    } else {
        let discovery = loop {
            let entered = ask(
                inv,
                &format!(
                    "Base URL{}",
                    if base.is_empty() {
                        String::new()
                    } else {
                        format!(" [{base}]")
                    }
                ),
            )?;
            if !entered.is_empty() {
                base = entered;
            }
            if !url::Url::parse(&base).is_ok_and(|u| {
                ["http", "https"].contains(&u.scheme())
                    && u.username().is_empty()
                    && u.password().is_none()
            }) {
                inv.io.line("Check the URL and try again.");
                continue;
            }
            if !key_asked {
                secret = key(inv, current, &mut source, &mut source_asked)?;
                key_asked = true;
            }
            let d = loop {
                let mut p = json!({"base_url":base});
                if let Some(var) = source.strip_prefix("env:") {
                    if let Some(k) = inv.env.vars.get(var) {
                        p["key"] = json!(k);
                        inv.secrets.push(k.clone());
                    }
                } else if let Some(k) = &secret {
                    p["key"] = json!(k);
                }
                let d = inv.call("account.models", p)?;
                if d["listed"] != true && d["error"] == "refused" {
                    inv.io.line("The key was refused.");
                    secret = key(inv, current, &mut source, &mut source_asked)?;
                    continue;
                }
                break d;
            };
            if d["listed"] != true
                && ["unreachable", "invalid_url", "timeout"].contains(&text(&d, "error"))
            {
                inv.io
                    .line("Endpoint unreachable. Check the URL and try again.");
                continue;
            }
            break d;
        };
        Some(choose_models(inv, &discovery)?)
    };
    let usage = loop {
        let a = ask(
            inv,
            &format!(
                "Usage — quota (a plan with limits), metered (pay per token), unmetered (free/local){}",
                current["usage"]
                    .as_str()
                    .map(|s| format!(" [{s}]"))
                    .unwrap_or_default()
            ),
        )?;
        let a = if a.is_empty() {
            text(current, "usage").to_owned()
        } else {
            a
        };
        if ["quota", "metered", "unmetered"].contains(&a.as_str()) {
            break a;
        }
        inv.io.line("Usage must be quota, metered or unmetered.");
    };
    let mut p = json!({"name":name,"key_source":source,"usage":usage});
    if let Some(var) = source.strip_prefix("env:") {
        p["key_source"] = json!("env");
        p["env_var"] = json!(var);
    }
    if let Some(k) = secret {
        p["key"] = json!(k);
    }
    if let Some(models) = models {
        p["models"] = json!(models);
        p["base_url"] = json!(base);
    }
    if usage == "metered" {
        let budget = current["weeklyTokens"].as_u64().filter(|n| *n != 0);
        loop {
            let a = ask(
                inv,
                &format!(
                    "Weekly token budget (e.g. 50M, Enter for none){}",
                    budget.map(|n| format!(" [{n}]")).unwrap_or_default()
                ),
            )?;
            if a.is_empty() {
                if let Some(n) = budget {
                    p["weekly_tokens"] = json!(n);
                }
                break;
            }
            match size(Some(&a), 0) {
                Ok(n) => {
                    p["weekly_tokens"] = json!(n);
                    break;
                }
                Err(_) => inv
                    .io
                    .line("Enter a positive weekly token budget, for example 50M or 2000000."),
            }
        }
    }
    if usage == "quota" {
        loop {
            let a = ask(inv, "Quota source [arkcli]")?;
            if a.is_empty() || a == "arkcli" {
                break;
            }
            inv.io
                .line("Quota source must be arkcli, the only supported quota reader.");
        }
        p["quota_source"] = json!("arkcli");
        let found = inv.env.vars.get("PATH").is_some_and(|path| {
            std::env::split_paths(path).any(|dir| dir.join("arkcli").is_file())
        });
        if !found {
            inv.io.line("Note: arkcli is not on PATH, so usage for this account will show as unknown until it is installed.");
        }
    }
    p["test"] = json!(!matches!(
        ask(
            inv,
            "Test with a short task now? Uses a few hundred tokens. [Y/n]"
        )?
        .to_ascii_lowercase()
        .as_str(),
        "n" | "no"
    ));
    if !editing {
        p["kind"] = json!("endpoint");
    }
    let r = inv.call(
        if adopting {
            "account.adopt"
        } else if editing {
            "account.edit"
        } else {
            "account.add"
        },
        p,
    )?;
    inv.io.line(&endpoint_message(name, &r, !editing));
    Ok(0)
}
