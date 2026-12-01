//! Native `plugin` (`src/commands/plugins.ts`). Plugin subcommands are op-backed
//! (`plugin.list`/`enable`/`disable`/`remove`/`doctor`/`ui.list`/
//! `settings.get`/`settings.set`); `install`/`update`/`status`/`uninstall`
//! manage pacer's own Orca panel plugin and are routed to `pluginCli` (Orca).

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use serde_json::{Value, json};

const ORCA_VERBS: &[&str] = &["uninstall", "install", "update", "status"];

fn usage() -> String {
    "usage: pacer plugin list [--json] | enable <id> [--yes] | disable <id> | remove <id> | doctor [<id>] [--json]\n       pacer plugin settings get <id> | set <id> --values <json> [--rev <n>]   |   pacer plugin ui list [--json]\n       pacer plugin install [--approve <fingerprint>] | update [--approve <fingerprint>] | status | uninstall   (pacer's own Orca panel plugin)".to_string()
}

/// `commandArgs` for plugin: positional plus `--values`/`--rev` (values) and
/// `--json`/`--yes` (booleans).
struct Args {
    pos: Vec<String>,
    values: Option<String>,
    rev: Option<String>,
    json: bool,
    yes: bool,
}

fn parse_args(args: &[String]) -> Args {
    let mut a = Args {
        pos: Vec::new(),
        values: None,
        rev: None,
        json: false,
        yes: false,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with("--") {
            a.pos.push(arg.clone());
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--json" => {
                a.json = true;
                i += 1;
            }
            "--yes" => {
                a.yes = true;
                i += 1;
            }
            "--values" | "--rev" => {
                if let Some(v) = args.get(i + 1) {
                    if arg == "--values" {
                        a.values = Some(v.clone());
                    } else {
                        a.rev = Some(v.clone());
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    a
}

pub fn plugin(args: &[String], env: &Env) -> CmdResult {
    let (verb, rest): (Option<&str>, &[String]) = match args.split_first() {
        Some((v, r)) => (Some(v.as_str()), r),
        None => (None, &[]),
    };
    if let Some(v) = verb {
        if ORCA_VERBS.contains(&v) {
            return orca_cmd(v, rest, env);
        }
    }
    let Some(verb) = verb else {
        return CmdResult::fail(2, usage());
    };
    if verb == "run" {
        return CmdResult::fail(2, "usage: pacer plugin run <id>");
    }
    let a = parse_args(rest);
    let client = match connect(env, ConnectOpts::default()) {
        Ok(c) => c,
        Err(e) => return CmdResult::fail(2, format!("pacer: {}", e.message)),
    };
    let call = |op: &str, params: Value| -> Result<Value, String> {
        client.call(op, params).map_err(|e| e.message)
    };
    let res: Result<CmdResult, String> = (|| match verb {
        "list" => {
            let r = call("plugin.list", json!({}))?;
            let plugins = r
                .get("plugins")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            if a.json {
                return Ok(CmdResult::ok(
                    serde_json::to_string_pretty(&json!({ "plugins": plugins }))
                        .unwrap_or_default(),
                ));
            }
            let arr = plugins.as_array().cloned().unwrap_or_default();
            if arr.is_empty() {
                return Ok(CmdResult::ok("no plugins"));
            }
            let mut lines = Vec::new();
            for p in &arr {
                let id = p.get("id").and_then(Value::as_str).unwrap_or("");
                let version = p.get("version").and_then(Value::as_str).unwrap_or("");
                let state = p.get("state").and_then(Value::as_str).unwrap_or("");
                let tier = p.get("tier").and_then(Value::as_str).unwrap_or("");
                let bundled = p.get("bundled").and_then(Value::as_bool).unwrap_or(false);
                let contributes = p
                    .get("contributes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let error = p.get("error").and_then(Value::as_str).unwrap_or("");
                let mut line = format!(
                    "{:24} {:10} {:12} {:10} {}",
                    id,
                    version,
                    state,
                    tier,
                    if bundled { "bundled" } else { "installed" }
                );
                if !contributes.is_empty() {
                    let list: Vec<&str> = contributes.iter().filter_map(|c| c.as_str()).collect();
                    if !list.is_empty() {
                        line.push_str(&format!("  {}", list.join(", ")));
                    }
                }
                if !error.is_empty() {
                    line.push_str(&format!("\n  {error}"));
                }
                lines.push(line);
            }
            Ok(CmdResult::ok(lines.join("\n")))
        }
        "enable" | "disable" | "remove" | "doctor" | "ui" | "settings" => {
            plugin_verb(verb, &a, &call)
        }
        _ => Ok(CmdResult::fail(2, usage())),
    })();
    match res {
        Ok(r) => r,
        Err(e) => CmdResult::fail(
            if is_core(e.as_str()) { 1 } else { 2 },
            format!("pacer: {e}"),
        ),
    }
}

fn plugin_verb(
    verb: &str,
    a: &Args,
    call: &dyn Fn(&str, Value) -> Result<Value, String>,
) -> Result<CmdResult, String> {
    match verb {
        "enable" => {
            if a.pos.len() != 1 {
                return Ok(CmdResult::fail(2, usage()));
            }
            let mut r = call("plugin.enable", json!({ "id": a.pos[0] }))?;
            if r.get("state").and_then(Value::as_str) == Some("needs_grant") {
                let needs = r
                    .get("needs")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let surfaces = r
                    .get("surfaces")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let workflows = r
                    .get("workflows")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if !needs.is_empty() || !surfaces.is_empty() || !workflows.is_empty() {
                    if !a.yes {
                        return Ok(CmdResult::fail(
                            1,
                            format!("pacer: {} not enabled.", a.pos[0]),
                        ));
                    }
                    r = call("plugin.enable", json!({ "id": a.pos[0], "grant": true }))?;
                }
            }
            let id = r.get("id").and_then(Value::as_str).unwrap_or("");
            let state = r.get("state").and_then(Value::as_str).unwrap_or("");
            Ok(CmdResult::ok(format!("{id}: {state}")))
        }
        "disable" => {
            if a.pos.len() != 1 {
                return Ok(CmdResult::fail(2, usage()));
            }
            let r = call("plugin.disable", json!({ "id": a.pos[0] }))?;
            let id = r.get("id").and_then(Value::as_str).unwrap_or("");
            let state = r.get("state").and_then(Value::as_str).unwrap_or("");
            Ok(CmdResult::ok(format!("{id}: {state}")))
        }
        "remove" => {
            if a.pos.len() != 1 {
                return Ok(CmdResult::fail(2, usage()));
            }
            call("plugin.remove", json!({ "id": a.pos[0] }))?;
            Ok(CmdResult::ok(format!("removed {}", a.pos[0])))
        }
        "doctor" => {
            let params = if a.pos.is_empty() {
                json!({})
            } else {
                json!({ "id": a.pos[0] })
            };
            let r = call("plugin.doctor", params)?;
            let reports = r
                .get("reports")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            if a.json {
                return Ok(CmdResult::ok(
                    serde_json::to_string_pretty(&json!({ "reports": reports }))
                        .unwrap_or_default(),
                ));
            }
            let arr = reports.as_array().map(|a| a.clone()).unwrap_or_default();
            if arr.is_empty() {
                return Ok(CmdResult::ok("no plugins"));
            }
            let mut lines = Vec::new();
            let mut all_ok = true;
            for rep in &arr {
                let id = rep.get("id").and_then(Value::as_str).unwrap_or("");
                let ok = rep.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let state = rep.get("state").and_then(Value::as_str).unwrap_or("");
                let served = rep
                    .get("served")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let restarts = rep.get("restarts").and_then(Value::as_u64).unwrap_or(0);
                let error = rep.get("error").and_then(Value::as_str).unwrap_or("");
                let host = rep
                    .get("protocol")
                    .and_then(|p| p.get("host"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let plugin_v = rep
                    .get("protocol")
                    .and_then(|p| p.get("plugin"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                all_ok &= ok;
                let served_list: Vec<&str> = served.iter().filter_map(|s| s.as_str()).collect();
                let served_joined = served_list.join(", ");
                let serves = if served_list.is_empty() {
                    "-".to_string()
                } else {
                    served_joined
                };
                let mut line = format!(
                    "{:24} {}  {}  protocol {} (host {})  serves {}  restarts {}",
                    id,
                    if ok { "ok" } else { "FAIL" },
                    state,
                    plugin_v,
                    host,
                    serves,
                    restarts
                );
                if !error.is_empty() {
                    line.push_str(&format!("\n  {error}"));
                }
                lines.push(line);
            }
            let out = {
                let mut out = String::new();
                for line in &lines {
                    out.push_str(line);
                    out.push('\n');
                }
                out
            };
            Ok(CmdResult {
                code: if all_ok { 0 } else { 1 },
                out,
                err: String::new(),
                keep_alive: false,
            })
        }
        "ui" => {
            if a.pos.first().map(String::as_str) != Some("list") {
                return Ok(CmdResult::fail(2, usage()));
            }
            let r = call("plugin.ui.list", json!({}))?;
            let surfaces = r
                .get("surfaces")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            if a.json {
                return Ok(CmdResult::ok(
                    serde_json::to_string_pretty(&json!({ "surfaces": surfaces }))
                        .unwrap_or_default(),
                ));
            }
            let arr = surfaces.as_array().map(|s| s.clone()).unwrap_or_default();
            if arr.is_empty() {
                return Ok(CmdResult::ok("no plugin surfaces"));
            }
            let mut lines = Vec::new();
            for s in &arr {
                let plugin = s.get("plugin").and_then(Value::as_str).unwrap_or("");
                let surface = s.get("surface").and_then(Value::as_str).unwrap_or("");
                let id = s.get("id").and_then(Value::as_str).unwrap_or("");
                let title = s.get("title").and_then(Value::as_str).unwrap_or("");
                let visible = s.get("visible").and_then(Value::as_bool).unwrap_or(true);
                lines.push(format!(
                    "{:24} {:10} {:20} {}{}",
                    plugin,
                    surface,
                    id,
                    title,
                    if visible { "" } else { "  (hidden)" }
                ));
            }
            Ok(CmdResult::ok(lines.join("\n")))
        }
        "settings" => {
            let action = a.pos.first().map(String::as_str);
            let id = a.pos.get(1).cloned();
            let Some(id) = id else {
                return Ok(CmdResult::fail(2, usage()));
            };
            if action != Some("get") && action != Some("set") {
                return Ok(CmdResult::fail(2, usage()));
            }
            let current = call("plugin.settings.get", json!({ "plugin": id }))?;
            if action == Some("get") {
                return Ok(CmdResult::ok(
                    serde_json::to_string_pretty(&current).unwrap_or_default(),
                ));
            }
            let Some(values_str) = &a.values else {
                return Ok(CmdResult::fail(
                    2,
                    "usage: pacer plugin settings set <id> --values '<json object>' [--rev <n>]"
                        .to_string(),
                ));
            };
            let values: Value = match serde_json::from_str(values_str) {
                Ok(v) => v,
                Err(_) => return Ok(CmdResult::fail(2, "pacer: --values is not valid JSON")),
            };
            if !(values.is_object()) {
                return Ok(CmdResult::fail(2, "pacer: --values must be a JSON object"));
            }
            let expect_rev = a
                .rev
                .as_deref()
                .and_then(|r| r.parse::<u64>().ok())
                .unwrap_or_else(|| current.get("rev").and_then(Value::as_u64).unwrap_or(0));
            let saved = call(
                "plugin.settings.set",
                json!({ "plugin": id, "values": values, "expect_rev": expect_rev }),
            )?;
            let rev = saved.get("rev").and_then(Value::as_u64).unwrap_or(0);
            Ok(CmdResult::ok(format!(
                "saved {id} settings (revision {rev})"
            )))
        }
        _ => Ok(CmdResult::fail(2, usage())),
    }
}

fn is_core(msg: &str) -> bool {
    msg.starts_with("uno") || msg.contains("need") // conservative; CoreError is exit 1
}

/// Route pacer's own Orca panel plugin verbs to `pluginCli` (`src/plugin/cli.ts`).
fn orca_cmd(verb: &str, rest: &[String], env: &Env) -> CmdResult {
    let _ = (verb, rest, env);
    // The Orca panel plugin path executes `orca plugin ...` via a retained child.
    CmdResult::fail(
        2,
        format!("pacer plugin {verb}: requires the Orca panel plugin runtime"),
    )
}
