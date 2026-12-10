//! What the radio does with the state: its advert config and the observations it pushes
//! (`src/discovery/radio.ts`), as in-process calls. The radio itself is `pacer-server`'s
//! `serve/discovery.rs`.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use crate::{
    discovery_ops::{State, int, read_state, update_state},
    network::{NetworkInfo, current_network, interface_ipv4},
    network_ops::{adopt_network, find_network, network_key},
    policy::{is_discovery_id, prompt_due, prune_seen, take_prompt},
    sanitize::{sanitize_text, sanitize_value},
};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Map, Value, json};
use std::{
    net::Ipv4Addr,
    sync::{LazyLock, Mutex, MutexGuard},
};

const MAX_BATCH: usize = 64;
const DISCARD_PORT: u16 = 9;

#[derive(Default)]
struct Memory {
    /// The network the radio last built its config on, under its entry key.
    network: Option<NetworkInfo>,
    /// The machine name this machine advertises, as of the last config.
    name: Option<String>,
}

static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);

fn memory() -> MutexGuard<'static, Memory> {
    MEMORY.lock().unwrap_or_else(|p| p.into_inner())
}

/// The network the radio last pulled its config on, under its entry key.
pub fn radio_network() -> Option<NetworkInfo> {
    memory().network.clone()
}

/// Forgets the last network and name, for tests.
#[doc(hidden)]
pub fn reset_radio_for_tests() {
    *memory() = Memory::default();
}

fn no_iface(rev: Value, enabled: bool, listen: bool) -> Value {
    json!({
        "rev": rev, "enabled": enabled, "listen": listen,
        "iface": null, "ifaceAddr": null, "ifaceMask": null, "advertise": null
    })
}

/// What the radio should do (`RadioConfig`): `advertise` is null unless the user approved the
/// current network; `iface` is the default route's interface, the only one the radio may use
/// (SEC-11), with its IPv4 address and netmask. `name` is the machine name and `version` the
/// pacer version, the only values besides the per-network id an advert carries. `name(true)`
/// ensures the identity and gives its name; `name(false)` gives the name only if it exists.
pub async fn build_radio_config(
    ctx: &Ctx,
    version: &str,
    name: impl Fn(bool) -> Option<String>,
) -> Value {
    let found = if read_state(ctx).doc["enabled"] == true {
        current_network().await
    } else {
        None
    };
    let v4 = found.as_ref().and_then(|n| interface_ipv4(&n.iface, &n.gw));
    radio_config(ctx, found, v4, version, name)
}

/// [`build_radio_config`] over a network and interface address already probed.
pub fn radio_config(
    ctx: &Ctx,
    found: Option<NetworkInfo>,
    v4: Option<(Ipv4Addr, Ipv4Addr)>,
    version: &str,
    name: impl Fn(bool) -> Option<String>,
) -> Value {
    let state = read_state(ctx);
    if state.corrupt || state.doc["enabled"] != true {
        memory().network = None;
        return no_iface(state.doc["rev"].clone(), false, false);
    }
    let Some(found) = found else {
        memory().network = None;
        return no_iface(state.doc["rev"].clone(), true, false);
    };
    let iface = json!({
        "iface": found.iface,
        "ifaceAddr": v4.map(|v| v.0.to_string()),
        "ifaceMask": v4.map(|v| v.1.to_string()),
    });
    let mut state = state;
    let known = find_network(&networks(&state), &found);
    if known.as_ref().is_none_or(|(_, adopt)| *adopt) {
        let net = found.clone();
        // A failed write leaves the answer for the next pull.
        if let Ok(next) = update_state(ctx, None, false, move |s| {
            adopt_network(s, &net);
            Ok(())
        }) {
            state = next;
        }
    }
    let key = network_key(&networks(&state), &found);
    memory().network = Some(NetworkInfo {
        key: key.clone(),
        ..found
    });
    let entry = networks(&state).get(&key).cloned().unwrap_or(Value::Null);
    // The identity is created only to advertise; the question reads the name that exists.
    let name = name(entry["advertise"] == true);
    memory().name.clone_from(&name);
    let mut config = json!({
        "rev": state.doc["rev"], "enabled": true, "listen": true,
        "iface": iface["iface"], "ifaceAddr": iface["ifaceAddr"], "ifaceMask": iface["ifaceMask"],
        "advertise": null,
    });
    if entry["advertise"] != true || name.is_none() {
        return config;
    }
    // SEC-11: only the per-network id, the machine name and the version; never the machine id or
    // the OS user name.
    let id = entry["discoveryId"].clone();
    let mut txt = Map::new();
    txt.insert("id".into(), id.clone());
    txt.insert(
        "name".into(),
        json!(
            name.as_deref()
                .and_then(|n| sanitize_text(n, 64))
                .unwrap_or_else(|| "pacer".into())
        ),
    );
    txt.insert(
        "v".into(),
        json!(sanitize_text(version, 32).unwrap_or_default()),
    );
    config["advertise"] = json!({"instance": id, "port": DISCARD_PORT, "txt": txt});
    config
}

fn networks(state: &State) -> Map<String, Value> {
    state.object("networks").cloned().unwrap_or_default()
}

/// What `record_observations` did: how many were stored and the `discovery.found` events of the
/// machines a prompt was taken for.
#[derive(Debug, Default)]
pub struct Recorded {
    pub accepted: usize,
    pub events: Vec<Value>,
}

/// Records sanitized observations (SEC-16: every field is untrusted) under the radio's network.
/// A corrupt state file leaves discovery off, and only the switch may replace it.
pub fn record_observations(
    ctx: &Ctx,
    batch: &[Value],
    network: Option<&NetworkInfo>,
) -> Result<Recorded, CoreError> {
    let mut out = Recorded::default();
    if batch.is_empty() {
        return Ok(out);
    }
    // Observations still queued when discovery was turned off (or the state failed closed) are dropped.
    let current = read_state(ctx);
    if current.corrupt || current.doc["enabled"] != true {
        return Ok(out);
    }
    let now = ctx.now.floor();
    let network_key = network.map(|n| n.key.clone());
    let mut prompted: Vec<String> = Vec::new();
    let state = update_state(ctx, None, false, |s| {
        let own: Vec<String> = networks(s)
            .values()
            .filter_map(|n| {
                n.get("discoveryId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        let muted = network_key
            .as_deref()
            .is_some_and(|key| networks(s).get(key).is_some_and(|n| n["muted"] == true));
        let silenced = s.object("silenced").cloned().unwrap_or_default();
        for o in batch.iter().take(MAX_BATCH) {
            let Some(id) = o
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| is_discovery_id(id))
            else {
                continue;
            };
            if own.iter().any(|mine| mine == id) {
                continue;
            }
            let Some(seen) = s.doc.get_mut("seen").and_then(Value::as_object_mut) else {
                continue;
            };
            let prev = seen.get(id).and_then(Value::as_object).cloned();
            let mut entry = prev.clone().unwrap_or_default();
            let text =
                |key: &str, max: usize| sanitize_value(o.get(key).unwrap_or(&Value::Null), max);
            entry.insert("discoveryId".into(), json!(id));
            entry.insert(
                "name".into(),
                json!(text("name", 64).unwrap_or_else(|| "Unnamed pacer".into())),
            );
            entry.insert("version".into(), json!(text("v", 32).unwrap_or_default()));
            entry.insert("hints".into(), json!(text("h", 200).unwrap_or_default()));
            entry.insert(
                "network".into(),
                json!(network_key.clone().unwrap_or_default()),
            );
            let first = prev.as_ref().and_then(|p| p.get("firstSeen")).cloned();
            entry.insert("firstSeen".into(), first.unwrap_or(json!(now as i64)));
            entry.insert("lastSeen".into(), json!(now as i64));
            let prompted_at = prev
                .as_ref()
                .and_then(|p| p.get("promptedAt"))
                .and_then(Value::as_f64);
            let due = !muted && prompt_due(&silenced, id, prompted_at, now);
            seen.insert(id.to_owned(), Value::Object(entry));
            out.accepted += 1;
            if due && take_prompt(&mut s.doc, now) {
                if let Some(Value::Object(x)) = s
                    .doc
                    .get_mut("seen")
                    .and_then(Value::as_object_mut)
                    .and_then(|seen| seen.get_mut(id))
                {
                    x.insert("promptedAt".into(), json!(now as i64));
                }
                prompted.push(id.to_owned());
            }
        }
        prune_seen(&mut s.doc, now);
        Ok(())
    })?;
    for id in prompted {
        let Some(x) = state.object("seen").and_then(|seen| seen.get(&id)) else {
            continue;
        };
        out.events.push(json!({
            "type": "discovery.found",
            "data": {"discoveryId": id, "name": x["name"], "version": x["version"]},
        }));
    }
    Ok(out)
}

/// The "let your other machines find this one" question when it is open: the radio is
/// available (pulled its config in the last 30 s), discovery is on, and the network it is on has
/// no answer yet.
pub fn open_network_question(ctx: &Ctx) -> Option<Value> {
    if !crate::network::radio_available() {
        return None;
    }
    let state = read_state(ctx);
    if state.corrupt || state.doc["enabled"] != true {
        return None;
    }
    let (net, name) = {
        let memory = memory();
        (memory.network.clone()?, memory.name.clone()?)
    };
    let entry = networks(&state).get(&net.key).cloned()?;
    (entry["advertise"].is_null()).then(|| {
        json!({
            "key": net.key,
            "label": entry["label"],
            "name": name,
            "networksRev": int(&state.doc["networksRev"]),
        })
    })
}

#[cfg(test)]
mod tests;
