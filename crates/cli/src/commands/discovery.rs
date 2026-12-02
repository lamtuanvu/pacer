//! Native `discovery` (`src/commands/discovery.ts:30-69`).

use super::{Env, caller_refusal, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::{
    api::pretty_indent,
    discovery::{format_list, format_networks},
};
use serde_json::Value;

const USAGE: &str = "usage: pacer discovery ls [--json] | on|off [--json] | pair|later|ignore <id-prefix> | mute-network | network [--advertise on|off] [--json]";

fn fail(message: impl AsRef<str>) -> CmdResult {
    CmdResult::fail(2, format!("pacer: {}", message.as_ref()))
}

pub fn discovery(args: &[String], env: &Env) -> CmdResult {
    let json = args.iter().any(|arg| arg == "--json");
    let rest: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--json")
        .cloned()
        .collect();
    let verb = rest.first().map(String::as_str).unwrap_or("ls");
    let more = &rest[rest.len().min(1)..];
    let mut advertise: Option<bool> = None;
    if verb == "network" && !more.is_empty() {
        if more.len() != 2 || more[0] != "--advertise" || !matches!(more[1].as_str(), "on" | "off")
        {
            return fail(USAGE);
        }
        advertise = Some(more[1] == "on");
    } else if if matches!(verb, "pair" | "later" | "ignore") {
        more.len() != 1
    } else {
        !matches!(verb, "ls" | "on" | "off" | "mute-network" | "network") || !more.is_empty()
    } {
        return fail(USAGE);
    }
    let op = match verb {
        "on" | "off" => "discovery.set",
        "ls" => "discovery.list",
        "network" if advertise.is_none() => "discovery.network.get",
        "network" | "mute-network" => "discovery.network.set",
        _ => "discovery.respond",
    };
    if let Some(refusal) = caller_refusal(env, op) {
        return fail(refusal);
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return super::explain_error(&error),
    };
    let print = |value: &Value, text: String| {
        CmdResult::ok(if json { pretty_indent(value, 2) } else { text })
    };
    if verb == "on" || verb == "off" {
        let result = match client.call(
            "discovery.set",
            serde_json::json!({"enabled": verb == "on"}),
        ) {
            Ok(result) => result,
            Err(error) => return super::explain_error(&error),
        };
        let enabled = result.get("enabled").and_then(Value::as_bool) == Some(true);
        return print(
            &result,
            if enabled {
                "Discovery is on."
            } else {
                "Discovery is off."
            }
            .into(),
        );
    }
    if verb == "ls" {
        let listing = match client.call("discovery.list", serde_json::json!({})) {
            Ok(listing) => listing,
            Err(error) => return super::explain_error(&error),
        };
        return print(&listing, format_list(&listing));
    }
    if verb == "network" || verb == "mute-network" {
        let current = match client.call("discovery.network.get", serde_json::json!({})) {
            Ok(current) => current,
            Err(error) => return super::explain_error(&error),
        };
        if verb == "network" && advertise.is_none() {
            return print(&current, format_networks(&current));
        }
        let key = current
            .get("current")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let has_current = current
            .get("networks")
            .and_then(Value::as_array)
            .is_some_and(|networks| {
                networks
                    .iter()
                    .any(|row| row.get("key").and_then(Value::as_str) == Some(key))
            });
        if key.is_empty() || !has_current {
            return fail(
                "this machine's current network is unknown, so there is nothing to change.",
            );
        }
        if let Some(refusal) = caller_refusal(env, "discovery.network.set") {
            return fail(refusal);
        }
        let revision = current.get("networksRev").cloned().unwrap_or(Value::Null);
        let mut params = serde_json::Map::new();
        params.insert("network".into(), serde_json::json!(key));
        if verb == "mute-network" {
            params.insert("muted".into(), serde_json::json!(true));
        } else {
            params.insert("advertise".into(), serde_json::json!(advertise));
        }
        params.insert("expect_rev".into(), revision);
        let changed = match client.call("discovery.network.set", Value::Object(params)) {
            Ok(changed) => changed,
            Err(error) => return super::explain_error(&error),
        };
        return print(&changed, format_networks(&changed));
    }
    let prefix = more[0].to_lowercase();
    let listing = match client.call("discovery.list", serde_json::json!({})) {
        Ok(listing) => listing,
        Err(error) => return super::explain_error(&error),
    };
    let matches: Vec<&Value> = listing
        .get("found")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|row| {
                    row.get("discoveryId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| id.starts_with(&prefix))
                })
                .collect()
        })
        .unwrap_or_default();
    if matches.len() > 1 {
        return fail(format!(
            "{prefix} is ambiguous; it matches {} machines.",
            matches.len()
        ));
    }
    let Some(machine) = matches.first() else {
        return fail(format!(
            "no found machine matches {prefix}; it was not found."
        ));
    };
    if let Some(refusal) = caller_refusal(env, "discovery.respond") {
        return fail(refusal);
    }
    let discovery_id = machine.get("discoveryId").cloned().unwrap_or(Value::Null);
    let name = machine
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let result = match client.call(
        "discovery.respond",
        serde_json::json!({"discoveryId": discovery_id, "action": verb}),
    ) {
        Ok(result) => result,
        Err(error) => return super::explain_error(&error),
    };
    let pairing = result.get("pairing");
    let handed_over = pairing
        .and_then(|pairing| pairing.get("handedOver"))
        .and_then(Value::as_bool)
        == Some(true);
    let plugin = pairing
        .and_then(|pairing| pairing.get("plugin"))
        .and_then(Value::as_str)
        .filter(|plugin| !plugin.is_empty())
        .unwrap_or("a plugin");
    let text = if verb == "pair" {
        if handed_over {
            format!("Pairing with {name} continues in {plugin}.")
        } else {
            "No plugin that provides pairing is installed.".to_owned()
        }
    } else if verb == "later" {
        format!("No more prompts for {name} for 7 days.")
    } else {
        format!("{name} will not be offered again.")
    };
    print(&result, text)
}
