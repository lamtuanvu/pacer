//! Owners of usage readings (`src/usage/owner.ts`): the signed-in login for Claude, the folder for
//! Codex (qualified by host for a remote folder), and the account with its cap for metered spend.

use crate::folders::{
    default_account_folder, expand, orca_account_home, recorded_default_folder, resolve,
};
use crate::ledger::{LedgerAgent, LedgerOwner, LedgerWindow, num, read_ledger};
use hmac::{Hmac, Mac};
use pacer_foundation::Ctx;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::Sha256;
use std::path::PathBuf;

/// An opaque file name for an owner. The inputs are identifiers (an account id, a folder path),
/// not secrets; the keyed digest only keeps them out of file names and listings.
fn owner_id(parts: &[Value]) -> String {
    let text = pacer_js_json::stringify(&Value::Array(parts.to_vec()));
    let mut mac = Hmac::<Sha256>::new_from_slice(b"pacer-usage-ledger-owner")
        .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
    mac.update(text.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.truncate(32);
    hex
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// JavaScript's `\s`.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `/^\s*:/.test(text.slice(from, from + 256))`.
fn colon_follows(text: &str, from: usize) -> bool {
    text.get(from..).is_some_and(|rest| {
        rest.chars()
            .take(256)
            .find(|c| !js_space(*c))
            .is_some_and(|c| c == ':')
    })
}

/// The account id and organisation id Claude Code recorded for the signed-in login. The file can
/// be hundreds of KB, is read on every status line, and holds things pacer has no business loading,
/// so it is not parsed: only the login object's two id strings are picked out of the text.
fn recorded_login_ids(text: &str) -> Option<[String; 2]> {
    // One pass over the text: find the top-level "oauthAccount" member (the last one, as a JSON
    // parser would keep) and where its object ends. Braces and keys inside strings or nested
    // objects are not the login. Only ASCII bytes steer the scan, so byte offsets are exact.
    let bytes = text.as_bytes();
    let (mut depth, mut open, mut end) = (0i64, -1i64, -1i64);
    let mut pending = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            pending = depth == 1
                && i - start == 13
                && text
                    .get(start + 1..)
                    .is_some_and(|r| r.starts_with("oauthAccount"))
                && colon_follows(text, i + 1);
            i += 1;
            continue;
        }
        if c == b'{' || c == b'[' {
            if pending && depth == 1 {
                open = if c == b'{' { i as i64 } else { -1 };
                end = -1;
            }
            depth += 1;
            pending = false;
        } else if c == b'}' || c == b']' {
            depth -= 1;
            if c == b'}' && depth == 1 && open >= 0 && end < 0 {
                end = i as i64;
            }
        } else if !matches!(c, b':' | b' ' | b'\n' | b'\r' | b'\t') {
            // A later top-level login that is not an object (null after a sign-out) replaces an earlier one.
            if pending {
                open = -1;
                end = -1;
            }
            pending = false;
        }
        i += 1;
    }
    if open < 0 || end < 0 {
        return None;
    }
    let body = text.get(open as usize..=end as usize)?;
    let pick = |name: &str| -> Option<String> {
        let pattern = format!(r#""{name}"\s*:\s*"([^"\\]{{1,200}})""#);
        Regex::new(&pattern)
            .ok()?
            .captures(body)
            .map(|m| m[1].to_owned())
    };
    Some([pick("accountUuid")?, pick("organizationUuid")?])
}

/// The login signed in to a Claude Code config folder. Claude Code records who is signed in in
/// `.claude.json`: inside the folder when `CLAUDE_CONFIG_DIR` names it (`named`), beside the home
/// default folder when the variable is unset. Only the two id fields are read; no token, email or
/// name. The owner id is an opaque hash of them.
pub fn claude_login_owner(ctx: &Ctx, folder: &str, named: bool) -> Option<LedgerOwner> {
    let dir = expand(ctx, folder);
    let file = if !named && dir == resolve(ctx.home.join(".claude")) {
        ctx.home.join(".claude.json")
    } else {
        dir.join(".claude.json")
    };
    let text = String::from_utf8_lossy(&std::fs::read(file).ok()?).into_owned();
    let [account, organization] = recorded_login_ids(&text)?;
    Some(LedgerOwner {
        kind: "login",
        id: owner_id(&[json!("claude"), json!(account), json!(organization)]),
    })
}

/// Who owns a reading produced in a Claude Code config folder: the signed-in login, or the folder
/// itself when Claude Code recorded no login there (a token-only setup). A folder owner is never
/// shared, so a reading still cannot reach an account in another folder.
pub fn claude_owner(ctx: &Ctx, folder: &str, named: bool) -> LedgerOwner {
    claude_login_owner(ctx, folder, named).unwrap_or_else(|| LedgerOwner {
        kind: "folder",
        id: owner_id(&[
            json!("claude-folder"),
            json!(expand(ctx, folder).to_string_lossy()),
        ]),
    })
}

/// Environment variables that make Claude Code use a login other than the one its folder records.
const TOKEN_OVERRIDES: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"];

fn env_set<'a>(ctx: &'a Ctx, key: &str) -> Option<&'a str> {
    ctx.env
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

/// The owner of the Claude Code session this process runs inside. A session started with a token in
/// its environment is signed in as whoever that token belongs to, which the folder does not say, so
/// it owns its reading alone and no account shares it.
pub fn claude_session_owner(ctx: &Ctx) -> LedgerOwner {
    let named = env_set(ctx, "CLAUDE_CONFIG_DIR");
    let folder = named.map_or_else(|| resolve(ctx.home.join(".claude")), resolve);
    let folder_text = folder.to_string_lossy().into_owned();
    if TOKEN_OVERRIDES
        .iter()
        .any(|key| env_set(ctx, key).is_some())
    {
        return LedgerOwner {
            kind: "folder",
            id: owner_id(&[json!("claude-token-session"), json!(folder_text)]),
        };
    }
    claude_owner(ctx, &folder_text, named.is_some())
}

/// The folder a Claude or Codex account's own program uses on this machine.
pub fn local_account_folder(ctx: &Ctx, account: &Value) -> Option<PathBuf> {
    let kind = account["kind"]
        .as_str()
        .filter(|k| matches!(*k, "claude" | "codex"))?;
    match account["source"].as_str() {
        Some("default") => Some(resolve(default_account_folder(ctx, kind))),
        // Config folders are resolved without inspecting any credentials.
        Some("orca") => orca_account_home(ctx, kind, account["orcaAccount"].as_str().unwrap_or("")),
        _ => account["home"]
            .as_str()
            .filter(|h| !h.is_empty())
            .map(|h| expand(ctx, h)),
    }
}

/// The account's Codex folder on a host as configured there; Codex's own default when none is declared.
pub fn remote_codex_folder(host: &Value, account: &Value) -> String {
    host["accounts"][account["name"].as_str().unwrap_or("")]["home"]
        .as_str()
        .unwrap_or("~/.codex")
        .to_owned()
}

/// The owner of a Claude account's readings. pacer names the folder to Claude Code for every account
/// except the default one on its home default folder, and Claude Code then reads the login recorded
/// inside the folder; the account's owner is resolved the same way.
pub fn claude_account_owner(ctx: &Ctx, account: &Value) -> Option<LedgerOwner> {
    let folder = local_account_folder(ctx, account)?;
    let named = account["source"] != "default" || recorded_default_folder(ctx, "claude").is_some();
    Some(claude_owner(ctx, &folder.to_string_lossy(), named))
}

pub fn codex_folder_owner(host: Option<&str>, folder: &str) -> LedgerOwner {
    LedgerOwner {
        kind: "folder",
        id: owner_id(&[
            json!("codex"),
            json!(host.unwrap_or("local")),
            json!(folder),
        ]),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountOwner {
    pub agent: LedgerAgent,
    pub owner: LedgerOwner,
    pub host: Option<String>,
}

/// Every ledger file an account reads. A Claude account has the owner of its folder (none when the
/// folder cannot be found); a Codex account has its local folder and one per configured host; a
/// plan-command or metered endpoint has itself. Reactive and unmetered accounts have none.
pub fn account_owners(ctx: &Ctx, account: &Value, hosts: &Value) -> Vec<AccountOwner> {
    let usage = account["usage"].as_str().unwrap_or("");
    match account["kind"].as_str().unwrap_or("") {
        "claude" => {
            if usage != "quota" {
                return Vec::new();
            }
            claude_account_owner(ctx, account)
                .map(|owner| AccountOwner {
                    agent: LedgerAgent::Claude,
                    owner,
                    host: None,
                })
                .into_iter()
                .collect()
        }
        "codex" => {
            if usage != "quota" {
                return Vec::new();
            }
            let mut owners = Vec::new();
            if let Some(folder) = local_account_folder(ctx, account) {
                owners.push(AccountOwner {
                    agent: LedgerAgent::Codex,
                    owner: codex_folder_owner(None, &folder.to_string_lossy()),
                    host: None,
                });
            }
            let mut listed: Vec<&Value> = hosts
                .as_object()
                .map(|h| h.values().collect())
                .unwrap_or_default();
            listed.sort_by(|a, b| {
                pacer_js_json::js_semantics::locale_compare(
                    a["alias"].as_str().unwrap_or(""),
                    b["alias"].as_str().unwrap_or(""),
                )
            });
            for host in listed {
                let alias = text_of(host, "alias");
                owners.push(AccountOwner {
                    agent: LedgerAgent::Codex,
                    owner: codex_folder_owner(Some(&alias), &remote_codex_folder(host, account)),
                    host: Some(alias),
                });
            }
            owners
        }
        // A metered figure is a share of the account's cap, so a reading belongs to the cap it was
        // measured against: changing the cap starts a new file instead of showing the old share.
        "endpoint" if usage == "metered" || usage == "quota" => {
            let mut parts = vec![json!("endpoint"), json!(account["name"])];
            if usage == "metered" {
                parts.push(account["weeklyUsd"].clone());
                parts.push(account["weeklyTokens"].clone());
            }
            vec![AccountOwner {
                agent: LedgerAgent::Endpoint,
                owner: LedgerOwner {
                    kind: "account",
                    id: owner_id(&parts),
                },
                host: None,
            }]
        }
        _ => Vec::new(),
    }
}

fn plain(window: &LedgerWindow) -> Value {
    LedgerWindow {
        captured_at: None,
        ..window.clone()
    }
    .to_value()
}

/// The account's reading, straight from the ledger: the newest capture among its owner files.
/// Nothing is merged, aged or cached here; freshness is the caller's rule over `capturedAt`.
pub fn read_account_ledger(ctx: &Ctx, account: &Value, hosts: &Value) -> Value {
    let usage = account["usage"].as_str().unwrap_or("");
    if usage == "reactive" || usage == "unmetered" {
        return json!({"windows": [], "capturedAt": null, "stale": false, "source": usage});
    }
    let mut newest: Option<(f64, Value)> = None;
    for AccountOwner { agent, owner, host } in account_owners(ctx, account, hosts) {
        let Some(reading) = read_ledger(ctx, agent, &owner.id) else {
            continue;
        };
        if reading.captured_at > ctx.now
            || newest
                .as_ref()
                .is_some_and(|(at, _)| reading.captured_at <= *at)
        {
            continue;
        }
        // Windows the newest capture reported are the reading; ones carried from an earlier capture
        // follow as readings of their own, each with the time it was observed.
        let current: Vec<Value> = reading
            .windows
            .iter()
            .filter(|w| w.captured_at.is_none())
            .map(plain)
            .collect();
        let mut earlier: Vec<(f64, Vec<Value>)> = Vec::new();
        for w in reading.windows.iter().filter(|w| w.captured_at.is_some()) {
            let at = w.captured_at.unwrap_or_default();
            match earlier.iter_mut().find(|(t, _)| *t == at) {
                Some((_, windows)) => windows.push(plain(w)),
                None => earlier.push((at, vec![plain(w)])),
            }
        }
        earlier.sort_by(|a, b| b.0.total_cmp(&a.0));
        let alternatives: Vec<Value> = earlier
            .into_iter()
            .map(|(captured_at, windows)| {
                let mut alt = json!({"windows": windows, "capturedAt": num(captured_at),
                    "stale": false, "source": reading.source});
                if let Some(host) = &host {
                    alt["remoteHost"] = json!(host);
                }
                alt
            })
            .collect();
        let mut out = Map::new();
        out.insert("windows".into(), Value::Array(current));
        out.insert("capturedAt".into(), num(reading.captured_at));
        out.insert("stale".into(), json!(false));
        out.insert("source".into(), json!(reading.source));
        if !alternatives.is_empty() {
            out.insert("alternatives".into(), Value::Array(alternatives));
        }
        if let Some(spend) = reading.spend_usd {
            out.insert("spendUsd".into(), num(spend));
        }
        if let Some(host) = host {
            out.insert("remoteHost".into(), json!(host));
        }
        newest = Some((reading.captured_at, Value::Object(out)));
    }
    newest.map_or_else(
        || json!({"windows": [], "capturedAt": null, "stale": false}),
        |(_, reading)| reading,
    )
}
