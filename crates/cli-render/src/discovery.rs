//! Discovery text (`src/commands/discovery.ts:14-28`).

use serde_json::Value;

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn answer(advertise: Option<&Value>) -> &'static str {
    match advertise {
        Some(Value::Bool(true)) => "advertising",
        Some(Value::Bool(false)) => "not advertising",
        _ => "not answered",
    }
}

fn network_name(label: &str) -> String {
    if label.starts_with("Network ") {
        label.to_owned()
    } else {
        format!("Network {label}")
    }
}

pub fn format_list(listing: &Value) -> String {
    let head = if listing.get("enabled").and_then(Value::as_bool) != Some(true) {
        "Discovery is off.".to_owned()
    } else if listing.get("available").and_then(Value::as_bool) != Some(true) {
        "Discovery is unavailable: the pacer service is not running its LAN radio.".to_owned()
    } else if let Some(network) = listing.get("network").filter(|value| !value.is_null()) {
        let muted = network.get("muted").and_then(Value::as_bool) == Some(true);
        format!(
            "{}: {} as {}{}.",
            network_name(&text(network.get("label"))),
            answer(network.get("advertise")),
            text(network.get("name")),
            if muted { ", prompts muted" } else { "" }
        )
    } else {
        "Network unknown: this machine is not advertised.".to_owned()
    };
    let mut lines = vec![head];
    if let Some(warning) = listing.get("warning").and_then(Value::as_str)
        && !warning.is_empty()
    {
        lines.push(warning.to_owned());
    }
    let found = listing.get("found").and_then(Value::as_array);
    match found {
        Some(rows) if !rows.is_empty() => {
            lines.push("Found (names are unverified):".to_owned());
            for row in rows {
                let id = text(row.get("discoveryId"));
                let prefix: String = id.chars().take(8).collect();
                let version = text(row.get("version"));
                let version = if version.is_empty() { "-" } else { &version };
                let silenced = if row.get("silenced").and_then(Value::as_bool) == Some(true) {
                    "  silenced"
                } else {
                    ""
                };
                lines.push(format!(
                    "{prefix}  {}  {version}{silenced}",
                    text(row.get("name"))
                ));
            }
        }
        _ => lines.push("No pacer machines found.".to_owned()),
    }
    lines.join("\n")
}

pub fn format_networks(networks: &Value) -> String {
    let rows = match networks.get("networks").and_then(Value::as_array) {
        Some(rows) if !rows.is_empty() => rows,
        _ => return "No networks recorded.".to_owned(),
    };
    let current = networks.get("current").and_then(Value::as_str);
    rows.iter()
        .map(|row| {
            let marker = if row.get("key").and_then(Value::as_str) == current {
                "*"
            } else {
                " "
            };
            let muted = if row.get("muted").and_then(Value::as_bool) == Some(true) {
                "  prompts muted"
            } else {
                ""
            };
            format!(
                "{marker} {}  {}{muted}",
                text(row.get("label")),
                answer(row.get("advertise"))
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_found_and_networks() {
        let listing = json!({
            "available": true, "enabled": true,
            "network": {"label": "home-wifi", "advertise": null, "name": "pacer-k3x9", "muted": false},
            "found": [{"discoveryId": "abcdaaaaaaaaaaaaaaaaaa", "name": "studio", "version": "1", "silenced": false}],
            "warning": null
        });
        assert_eq!(
            format_list(&listing),
            "Network home-wifi: not answered as pacer-k3x9.\nFound (names are unverified):\nabcdaaaa  studio  1"
        );
        let networks = json!({
            "current": "k1",
            "networks": [{"key": "k1", "label": "home", "advertise": true, "muted": true}]
        });
        assert_eq!(
            format_networks(&networks),
            "* home  advertising  prompts muted"
        );
    }
}
