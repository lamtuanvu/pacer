//! Machine identity and LAN discovery argument/output parity.
use crate::{
    caller_policy,
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Value, json};
pub const ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::optional("args", "command and arguments")
}];
pub const MACHINE_FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::boolean("yes", "confirm key rotation"),
];
pub const DISCOVERY_FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("advertise", "<on|off>", "advertise on current network"),
];
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
pub(super) fn call(inv: &mut Invocation<'_>, op: &str, p: Value) -> Result<Value, CliError> {
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    caller_policy::check(
        inv.env,
        op,
        p.as_object()
            .ok_or_else(|| CliError::invalid("Invalid parameters"))?,
        Some(&cwd),
    )
    .map_err(|mut error| {
        error.exit = Some(2);
        error
    })?;
    inv.call(op, p)
}
fn print(inv: &mut Invocation<'_>, value: Value, text: String) -> Result<i32, CliError> {
    inv.io.line(&if inv.args.has("json") {
        serde_json::to_string_pretty(&value).unwrap_or_default()
    } else {
        text
    });
    Ok(0)
}
pub fn machine(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let verb = inv.args.pos(0).unwrap_or("show").to_owned();
    let rest = inv.args.positionals.get(1..).unwrap_or_default().to_vec();
    if !["show", "rename", "rotate"].contains(&verb.as_str())
        || (if verb == "rename" {
            rest.is_empty()
        } else {
            !rest.is_empty()
        })
        || (inv.args.has("yes") && verb != "rotate")
    {
        return Err(CliError::invalid(
            "usage: pacer machine show | rename <name> | rotate --yes [--json]",
        ));
    }
    if verb == "rotate" && !inv.args.has("yes") {
        return Err(CliError::invalid(
            "rotating the machine key replaces this machine's id; paired machines that cannot be told must pair again. Re-run with --yes.",
        ));
    }
    let value = match verb.as_str() {
        "show" => call(inv, "machine.get", json!({}))?,
        "rotate" => call(inv, "machine.rotate", json!({}))?,
        _ => {
            let current = call(inv, "machine.get", json!({}))?;
            call(
                inv,
                "machine.set",
                json!({"name":rest.join(" "),"expect_rev":current["rev"]}),
            )?
        }
    };
    let output = if verb == "rotate" {
        format!(
            "Machine key rotated.\nold id  {}\nnew id  {}",
            text(&value, "oldId"),
            text(&value, "newId")
        )
    } else {
        format!(
            "name  {}\nid    {}\nrev   {}{}",
            text(&value, "name"),
            text(&value, "id"),
            value["rev"],
            if value["cloneSuspected"] == true {
                "\nThis home looks copied from another machine. Run pacer machine rotate --yes to give it its own identity."
            } else {
                ""
            }
        )
    };
    print(inv, value, output)
}
fn answer(v: &Value) -> &str {
    if v.is_null() {
        "not answered"
    } else if *v == true {
        "advertising"
    } else {
        "not advertising"
    }
}
fn networks(value: &Value) -> String {
    let rows = value["networks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| {
            format!(
                "{} {}  {}{}",
                if n["key"] == value["current"] {
                    "*"
                } else {
                    " "
                },
                text(n, "label"),
                answer(&n["advertise"]),
                if n["muted"] == true {
                    "  prompts muted"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        "No networks recorded.".into()
    } else {
        rows.join("\n")
    }
}
fn listing(value: &Value) -> String {
    let network = &value["network"];
    let head = if value["enabled"] != true {
        "Discovery is off.".into()
    } else if value["available"] != true {
        "Discovery is unavailable: the pacer service is not running its LAN radio.".into()
    } else if network.is_null() {
        "Network unknown: this machine is not advertised.".into()
    } else {
        let label = text(network, "label");
        let label = if label.starts_with("Network ") {
            label.into()
        } else {
            format!("Network {label}")
        };
        format!(
            "{label}: {} as {}{}.",
            answer(&network["advertise"]),
            text(network, "name"),
            if network["muted"] == true {
                ", prompts muted"
            } else {
                ""
            }
        )
    };
    let mut rows = vec![head];
    if let Some(warning) = value["warning"].as_str().filter(|s| !s.is_empty()) {
        rows.push(warning.into());
    }
    let found = value["found"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            format!(
                "{}  {}  {}{}",
                text(f, "discoveryId").chars().take(8).collect::<String>(),
                text(f, "name"),
                f["version"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-"),
                if f["silenced"] == true {
                    "  silenced"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>();
    if found.is_empty() {
        rows.push("No pacer machines found.".into());
    } else {
        rows.push("Found (names are unverified):".into());
        rows.extend(found);
    }
    rows.join("\n")
}
pub fn discovery(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let verb = inv.args.pos(0).unwrap_or("ls").to_owned();
    let more = inv.args.positionals.get(1..).unwrap_or_default().to_vec();
    let targeted = ["pair", "later", "ignore"].contains(&verb.as_str());
    if (if targeted {
        more.len() != 1
    } else {
        !more.is_empty() || !["ls", "on", "off", "mute-network", "network"].contains(&verb.as_str())
    }) || (inv.args.has("advertise")
        && (verb != "network" || !matches!(inv.args.flag("advertise"), Some("on" | "off"))))
    {
        return Err(CliError::invalid(
            "usage: pacer discovery ls [--json] | on|off [--json] | pair|later|ignore <id-prefix> | mute-network | network [--advertise on|off] [--json]",
        ));
    }
    match verb.as_str() {
        "on" | "off" => {
            let value = call(inv, "discovery.set", json!({"enabled":verb=="on"}))?;
            let text = if value["enabled"] == true {
                "Discovery is on."
            } else {
                "Discovery is off."
            };
            print(inv, value, text.into())
        }
        "ls" => {
            let value = call(inv, "discovery.list", json!({}))?;
            let text = listing(&value);
            print(inv, value, text)
        }
        "network" | "mute-network" => {
            let mut value = call(inv, "discovery.network.get", json!({}))?;
            if verb == "mute-network" || inv.args.has("advertise") {
                if value["current"].is_null()
                    || !value["networks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|n| n["key"] == value["current"])
                {
                    return Err(CliError::invalid(
                        "this machine's current network is unknown, so there is nothing to change.",
                    ));
                }
                let mut p = json!({"network":value["current"],"expect_rev":value["networksRev"]});
                if verb == "mute-network" {
                    p["muted"] = json!(true);
                } else {
                    p["advertise"] = json!(inv.args.flag("advertise") == Some("on"));
                }
                value = call(inv, "discovery.network.set", p)?;
            }
            let text = networks(&value);
            print(inv, value, text)
        }
        _ => {
            let prefix = more[0].to_lowercase();
            let list = call(inv, "discovery.list", json!({}))?;
            let matches = list["found"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| text(f, "discoveryId").starts_with(&prefix))
                .collect::<Vec<_>>();
            if matches.len() > 1 {
                return Err(CliError::invalid(format!(
                    "{prefix} is ambiguous; it matches {} machines.",
                    matches.len()
                )));
            }
            let found = matches.first().ok_or_else(|| {
                CliError::invalid(format!(
                    "no found machine matches {prefix}; it was not found."
                ))
            })?;
            let value = call(
                inv,
                "discovery.respond",
                json!({"discoveryId":found["discoveryId"],"action":verb}),
            )?;
            let name = text(found, "name");
            let text = if verb == "pair" {
                if value["pairing"]["handedOver"] == true {
                    format!(
                        "Pairing with {name} continues in {}.",
                        value["pairing"]["plugin"].as_str().unwrap_or("a plugin")
                    )
                } else {
                    "No plugin that provides pairing is installed.".into()
                }
            } else if verb == "later" {
                format!("No more prompts for {name} for 7 days.")
            } else {
                format!("{name} will not be offered again.")
            };
            print(inv, value, text)
        }
    }
}
