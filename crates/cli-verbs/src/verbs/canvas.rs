//! Canvas CLI argument table over the existing operations.
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::{Ctx, api::Code};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
mod render;
const USAGE: &str = "usage: pacer canvas list | open <path> | create <path> --name <name> | show <id> | boards <id> | board get <id> <board> [--view <view>] | board set <id> <board> [--title <t>] [--status draft|ready|approved [--override-findings]] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none] | board remove <id> <board> | findings <id> [--board <b>] [--view <view>] [--severity block|warn|info] | check <id> [--board <b>] [--view <view>] | revisions <id> <board> | restore <id> <board> <hash> | export <id> --out <dir> | close <id> | screenshot <id> <board> [--view <view>] [--viewport <w>x<h>] [--theme light|dark] [--out <file>] | set <id> [--send-mode batch|immediate] [--forget-check-kinds] | attach <id> [--view <view>] [--lease <lease>] | detach <id> --lease <lease> [--view <view>] | comments <id> [--board <b>] [--state open|addressed|resolved] [--lease <lease>] | reply <thread> <text> [--lease <lease>] | addressed <thread> --revision <hash> | resolve <thread> | reopen <thread> | comment <id> <board> <text> [--at <x>,<y>] [--view <view>] | send <id> [--new-agent] [--view <view>] | wait <id> --lease <lease> [--view <view>] [--confirm <hand_over>] [--timeout <s>] | -- <text> (after --, the rest is text: pacer canvas reply <thread> -- <text>)";
pub const ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::optional("args", "canvas command and arguments")
}];
pub const FLAGS: &[Flag] = &[
    Flag::valued("name", "<value>", "name"),
    Flag::valued("view", "<value>", "view"),
    Flag::valued("title", "<value>", "title"),
    Flag::valued("status", "<value>", "status"),
    Flag::valued("x", "<value>", "x"),
    Flag::valued("y", "<value>", "y"),
    Flag::valued("w", "<value>", "w"),
    Flag::valued("h", "<value>", "h"),
    Flag::valued("section", "<value>", "section"),
    Flag::valued("viewport", "<value>", "viewport"),
    Flag::valued("variant-of", "<value>", "variant-of"),
    Flag::valued("board", "<value>", "board"),
    Flag::valued("severity", "<value>", "severity"),
    Flag::valued("out", "<value>", "out"),
    Flag::valued("theme", "<value>", "theme"),
    Flag::valued("send-mode", "<value>", "send-mode"),
    Flag::valued("lease", "<value>", "lease"),
    Flag::valued("state", "<value>", "state"),
    Flag::valued("revision", "<value>", "revision"),
    Flag::valued("at", "<value>", "at"),
    Flag::valued("confirm", "<value>", "confirm"),
    Flag::valued("timeout", "<value>", "timeout"),
    Flag::boolean("json", "json"),
    Flag::boolean("override-findings", "override-findings"),
    Flag::boolean("forget-check-kinds", "forget-check-kinds"),
    Flag::boolean("new-agent", "new-agent"),
];
struct Form {
    name: &'static str,
    op: &'static str,
    keys: &'static str,
    flags: &'static str,
    local: bool,
}
const FORMS: &[Form] = &[
    Form {
        name: "list",
        op: "canvas.project.list",
        keys: "",
        flags: "",
        local: false,
    },
    Form {
        name: "open",
        op: "canvas.project.open",
        keys: "path",
        flags: "",
        local: false,
    },
    Form {
        name: "create",
        op: "canvas.project.create",
        keys: "path",
        flags: "name",
        local: false,
    },
    Form {
        name: "show",
        op: "canvas.project.get",
        keys: "id",
        flags: "",
        local: false,
    },
    Form {
        name: "boards",
        op: "canvas.board.list",
        keys: "id",
        flags: "",
        local: false,
    },
    Form {
        name: "board get",
        op: "canvas.board.get",
        keys: "id board",
        flags: "view",
        local: true,
    },
    Form {
        name: "board set",
        op: "canvas.board.set",
        keys: "id board",
        flags: "title status x y w h section viewport variant-of override-findings",
        local: false,
    },
    Form {
        name: "board remove",
        op: "canvas.board.remove",
        keys: "id board",
        flags: "",
        local: false,
    },
    Form {
        name: "findings",
        op: "canvas.finding.list",
        keys: "id",
        flags: "board view severity",
        local: true,
    },
    Form {
        name: "check",
        op: "canvas.check.run",
        keys: "id",
        flags: "board view",
        local: false,
    },
    Form {
        name: "revisions",
        op: "canvas.board.revisions",
        keys: "id board",
        flags: "",
        local: false,
    },
    Form {
        name: "restore",
        op: "canvas.board.restore",
        keys: "id board hash",
        flags: "",
        local: false,
    },
    Form {
        name: "export",
        op: "canvas.project.export",
        keys: "id",
        flags: "out",
        local: true,
    },
    Form {
        name: "close",
        op: "canvas.project.close",
        keys: "id",
        flags: "",
        local: false,
    },
    Form {
        name: "screenshot",
        op: "canvas.board.screenshot",
        keys: "id board",
        flags: "view viewport theme out",
        local: false,
    },
    Form {
        name: "set",
        op: "canvas.project.set",
        keys: "id",
        flags: "send-mode forget-check-kinds",
        local: true,
    },
    Form {
        name: "attach",
        op: "canvas.attach",
        keys: "id",
        flags: "view lease",
        local: true,
    },
    Form {
        name: "detach",
        op: "canvas.detach",
        keys: "id",
        flags: "view lease",
        local: true,
    },
    Form {
        name: "comments",
        op: "canvas.comment.list",
        keys: "id",
        flags: "board state lease",
        local: true,
    },
    Form {
        name: "reply",
        op: "canvas.comment.reply",
        keys: "thread text",
        flags: "lease",
        local: true,
    },
    Form {
        name: "addressed",
        op: "canvas.comment.setState",
        keys: "thread",
        flags: "revision",
        local: true,
    },
    Form {
        name: "resolve",
        op: "canvas.comment.setState",
        keys: "thread",
        flags: "",
        local: true,
    },
    Form {
        name: "reopen",
        op: "canvas.comment.setState",
        keys: "thread",
        flags: "",
        local: true,
    },
    Form {
        name: "comment",
        op: "canvas.comment.add",
        keys: "id board text",
        flags: "at view",
        local: true,
    },
    Form {
        name: "send",
        op: "canvas.comment.send",
        keys: "id",
        flags: "new-agent view",
        local: true,
    },
    Form {
        name: "wait",
        op: "canvas.comment.wait",
        keys: "id",
        flags: "lease view confirm timeout",
        local: true,
    },
];
/// Keep commandArgs' canvas spellings/errors while using the same form/flag
/// table as dispatch. A bare -- makes the remaining words positional.
pub fn parse(args: &[String]) -> crate::args::Parse {
    use crate::args::{Parse, Parsed, UsageError};
    let fail = |problem: String| {
        Parse::Usage(UsageError {
            problem: render::terminal_text(&problem),
            bare: false,
        })
    };
    let cut = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let (head, tail) = args.split_at(cut);
    let board = head.first().is_some_and(|s| s == "board");
    let name = if board {
        format!(
            "board {}",
            head.get(1).map(String::as_str).unwrap_or_default()
        )
    } else {
        head.first().cloned().unwrap_or_default()
    };
    let Some(form) = FORMS.iter().find(|f| f.name == name) else {
        return fail(USAGE.into());
    };
    let start = if board { 2 } else { 1 };
    let mut parsed = Parsed {
        positionals: head[..start].to_vec(),
        ..Parsed::default()
    };
    let mut i = start;
    while i < head.len() {
        let word = &head[i];
        i += 1;
        if !word.starts_with("--") {
            parsed.positionals.push(word.clone());
            continue;
        }
        let key = &word[2..];
        if parsed.has(key) {
            return fail(format!("duplicate option: {word}"));
        }
        let flag = FLAGS.iter().find(|f| {
            f.name == key && (key == "json" || form.flags.split_whitespace().any(|k| k == key))
        });
        let Some(flag) = flag else {
            return fail(format!("unknown option or missing value: {word}"));
        };
        if flag.kind == crate::table::Kind::Bool {
            parsed.flags.push((flag.name, String::new()));
        } else if let Some(value) = head
            .get(i)
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
        {
            parsed.flags.push((flag.name, value.clone()));
            i += 1;
        } else {
            return fail(format!("unknown option or missing value: {word}"));
        }
    }
    if !tail.is_empty() {
        parsed.separator = Some(parsed.positionals.len());
        parsed.positionals.extend_from_slice(&tail[1..]);
    }
    // canvasCmd computes JSON from the raw pre-separator rest, including option values.
    if head.iter().skip(1).any(|a| a == "--json") && !parsed.has("json") {
        parsed.flags.push(("json", String::new()));
    }
    Parse::Ok(parsed)
}

fn usage() -> CliError {
    CliError::invalid(USAGE)
}
fn absolute(s: &str) -> Result<PathBuf, CliError> {
    let path = Path::new(s);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|e| CliError::invalid(e.to_string()))?
            .join(path)
    };
    Ok(path.components().fold(PathBuf::new(), |mut out, part| {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            _ => out.push(part.as_os_str()),
        }
        out
    }))
}
fn number(s: &str) -> Result<f64, CliError> {
    let raw = s.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n'
                | '\r'
                | '\u{000b}'
                | '\u{000c}'
                | ' '
                | '\u{00a0}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    });
    let n = if let Some((radix, digits)) = [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ]
    .iter()
    .find_map(|(prefix, radix)| raw.strip_prefix(prefix).map(|s| (*radix, s)))
    {
        if digits.is_empty() {
            f64::NAN
        } else {
            digits
                .chars()
                .try_fold(0.0, |n, c| {
                    c.to_digit(radix)
                        .map(|d| n * f64::from(radix) + f64::from(d))
                })
                .unwrap_or(f64::NAN)
        }
    } else {
        raw.parse::<f64>().unwrap_or(f64::NAN)
    };
    if raw.is_empty() || !n.is_finite() {
        Err(usage())
    } else {
        Ok(n)
    }
}
fn context(inv: &Invocation<'_>, lease: bool) -> Result<(Ctx, bool), CliError> {
    use std::io::IsTerminal;
    let mut ctx = Ctx::with(
        inv.env.home.clone(),
        inv.env.pacer_home.clone(),
        inv.env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    );
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    let executor = crate::caller_policy::executor_session(inv.env, &cwd);
    if executor {
        ctx.env.insert("PACER_ROLE".into(), "executor".into());
    }
    let human = !lease
        && std::io::stdin().is_terminal()
        && !executor
        && !inv.env.orchestrator()
        && ![
            "AI_AGENT",
            "OPENCODE",
            "CURSOR_AGENT",
            "PACER_PLANNER_SESSION",
            "CODEX_THREAD_ID",
            "CODEX_SANDBOX",
        ]
        .iter()
        .any(|k| ctx.env.get(*k).is_some_and(|v| !v.is_empty()))
        && ctx.env.get("CLAUDECODE").is_none_or(|v| v != "1");
    Ok((
        pacer_messaging_ops::msg_ops::with_http_caller(ctx, false, human),
        human,
    ))
}
fn runtime() -> Result<tokio::runtime::Runtime, CliError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::invalid(e.to_string()))
}
fn interrupted() -> CliError {
    let mut e = CliError::new(Code::Unavailable, "Interrupted");
    e.exit = Some(130);
    e
}
fn call(
    inv: &mut Invocation<'_>,
    op: &'static str,
    p: Value,
    local: bool,
) -> Result<Value, CliError> {
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    // Ungranted executor canvas calls stay in process, where native operations
    // enforce path, view and person checks using the caller's task identity.
    let executor = crate::caller_policy::executor_session(inv.env, &cwd)
        && inv.env.work_grant.is_none()
        && inv.env.run_grant.is_none()
        && inv.env.assistant_grant.is_none();
    if !executor {
        crate::caller_policy::check(inv.env, op, p.as_object().ok_or_else(usage)?, Some(&cwd))?;
    } else if op == "canvas.check.run" {
        return Err(CliError::new(
            Code::NotAllowed,
            "PACER_ROLE=executor: running the design checks is for the pacer service; ask the person or the planner to run them, and read the findings with canvas findings.",
        ));
    }
    if inv.env.work_grant.is_some()
        || inv.env.run_grant.is_some()
        || inv.env.assistant_grant.is_some()
    {
        if op == "canvas.comment.wait" {
            let client = inv.client_for(op)?;
            return runtime()?.block_on(async {
                tokio::select! {
                    r=client.call_cancellable(op,p,std::time::Duration::from_secs(3005))=>r,
                    _=tokio::signal::ctrl_c()=>Err(interrupted()),
                }
            });
        }
        return inv.call(op, p);
    }
    let (ctx, human) = context(inv, p.get("lease").is_some())?;
    if human && op == "canvas.board.set" && !inv.env.api_inprocess {
        let client = inv.client_for(op)?;
        if client.kind() == crate::client::Kind::Http {
            return client.call_as_human(op, p);
        }
    }
    if human
        && op == "canvas.board.set"
        && p["status"] == "approved"
        && !pacer_canvas::check::checkers(&ctx, p["id"].as_str().unwrap_or_default())
            .map_err(CliError::from)?
            .is_empty()
    {
        return Err(CliError::new(
            Code::Unavailable,
            "check plugins apply to this project and pacer is not running: start pacer, then try again",
        ));
    }
    if !local && !executor && !(human && op == "canvas.board.set") {
        return inv.call(op, p);
    }
    let registry = pacer_server::native::registry("");
    let entry = registry
        .get(op)
        .ok_or_else(|| CliError::from(registry.unknown_op(op, &[])))?;
    runtime()?.block_on(async {
        tokio::select! {
            value=(entry.call)(&ctx,p)=>value.map_err(CliError::from),
            _=tokio::signal::ctrl_c(), if op == "canvas.comment.wait"=>Err(interrupted()),
        }
    })
}
fn request(inv: &mut Invocation<'_>) -> Result<(String, Value), CliError> {
    let mut pos = inv.args.positionals.clone();
    let name = if pos.first().is_some_and(|s| s == "board") && pos.len() > 1 {
        let action = pos.remove(1);
        format!("{} {action}", pos.remove(0))
    } else if !pos.is_empty() {
        pos.remove(0)
    } else {
        return Err(usage());
    };
    let form = FORMS.iter().find(|f| f.name == name).ok_or_else(usage)?;
    let keys: Vec<_> = form.keys.split_whitespace().collect();
    if pos.len() != keys.len()
        || inv
            .args
            .flags
            .iter()
            .any(|(f, _)| *f != "json" && !form.flags.split_whitespace().any(|k| k == *f))
    {
        return Err(usage());
    }
    let mut p = json!({});
    for (key, value) in keys.iter().zip(&pos) {
        p[*key] = if *key == "path" {
            json!(absolute(value)?)
        } else {
            json!(value)
        };
    }
    for (key, value) in &inv.args.flags {
        if *key == "json" || *key == "out" && name == "screenshot" || *key == "at" {
            continue;
        }
        let mapped = match *key {
            "send-mode" => "send_mode",
            "forget-check-kinds" => "forget_check_kinds",
            "variant-of" => "variant_of",
            "override-findings" => "override_findings",
            "new-agent" => "new_agent",
            "timeout" => "timeout_s",
            k => k,
        };
        p[mapped] = match *key {
            "new-agent" | "forget-check-kinds" | "override-findings" => json!(true),
            "x" | "y" | "w" | "h" | "timeout" => json!(number(value)?),
            "variant-of" if value == "none" => Value::Null,
            "out" => json!(absolute(value)?),
            _ => json!(value),
        };
    }
    for (key, allowed) in [
        ("status", &["draft", "ready", "approved"][..]),
        ("state", &["open", "addressed", "resolved"][..]),
        ("severity", &["block", "warn", "info"][..]),
        ("send_mode", &["batch", "immediate"][..]),
        ("theme", &["light", "dark"][..]),
    ] {
        if let Some(v) = p.get(key)
            && !allowed.contains(&v.as_str().unwrap_or_default())
        {
            return Err(usage());
        }
    }
    for (form, flag) in [
        ("create", "name"),
        ("export", "out"),
        ("detach", "lease"),
        ("wait", "lease"),
        ("addressed", "revision"),
    ] {
        if name == form && !inv.args.has(flag) {
            return Err(usage());
        }
    }
    if name == "set" && !inv.args.has("send-mode") && !inv.args.has("forget-check-kinds") {
        return Err(usage());
    }
    if name == "board set" {
        if p.as_object().map_or(0, |p| p.len()) == 2
            || p["override_findings"] == true
                && !matches!(p["status"].as_str(), Some("ready" | "approved"))
        {
            return Err(usage());
        }
        if p.get("viewport").is_some_and(|v| {
            !["phone", "tablet", "desktop"].contains(&v.as_str().unwrap_or_default())
        }) {
            return Err(usage());
        }
    }
    if name == "wait"
        && let Some(n) = p.get("timeout_s").and_then(Value::as_f64)
    {
        if n.fract() != 0.0 || !(1.0..=3000.0).contains(&n) {
            return Err(usage());
        }
        p["timeout_s"] = json!(n as u64);
    }
    if name == "screenshot" {
        if let Some(v) = inv.args.flag("viewport") {
            let (w, h) = v.split_once('x').ok_or_else(usage)?;
            if [w, h]
                .iter()
                .any(|s| s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(usage());
            }
            p["viewport"] = json!({"w":number(w)?,"h":number(h)?});
        }
        if let Some(out) = inv.args.flag("out") {
            let (ctx, _) = context(inv, false)?;
            pacer_canvas::project::allowed(&ctx, &absolute(out)?).map_err(CliError::from)?;
        }
    }
    if name == "comment" {
        let at: Vec<_> = inv
            .args
            .flag("at")
            .unwrap_or("0,0")
            .split(',')
            .map(number)
            .collect::<Result<_, _>>()?;
        if at.len() != 2 {
            return Err(usage());
        }
        let b = call(
            inv,
            "canvas.board.get",
            json!({"id":p["id"],"board":p["board"],"view":p.get("view").cloned().unwrap_or(json!("base"))}),
            true,
        )?;
        p = json!({"id":p["id"],"text":p["text"],"anchor":{"board":b["id"],"view":b["view"],"file":b["file"],"boardX":at[0],"boardY":at[1]}});
    }
    if ["addressed", "resolve", "reopen"].contains(&name.as_str()) {
        p["state"] = json!(match name.as_str() {
            "addressed" => "addressed",
            "resolve" => "resolved",
            _ => "open",
        });
    }
    if ["board set", "board remove", "restore"].contains(&name.as_str()) {
        let state = call(inv, "canvas.project.get", json!({"id":p["id"]}), false)?;
        p["expect_rev"] = state["project"]["rev"].clone();
    }
    let mut value = call(inv, form.op, p, form.local)?;
    if name == "wait" {
        value = json!({"threads":value["threads"],"hand_over":value["hand_over"],"timedOut":value["timedOut"]});
    }
    if name == "screenshot"
        && let Some(out) = inv.args.flag("out")
    {
        let out = absolute(out)?;
        std::fs::copy(value["path"].as_str().unwrap_or_default(), &out)
            .map_err(|e| CliError::invalid(e.to_string()))?;
        value["path"] = json!(out);
    }
    Ok((name, value))
}
pub fn canvas(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match request(inv) {
        Ok((name, value)) => {
            let text = render::show(&name, &value, inv);
            let shown = if inv.args.has("json") {
                super::watch::terminal_json(&value, true)
            } else {
                text
            };
            if !shown.is_empty() {
                inv.io.line(&shown);
            }
            // The requested C6 wait contract uses the established waited-send timeout code.
            Ok(if name == "wait" && value["timedOut"] == true {
                2
            } else {
                0
            })
        }
        Err(mut e) => {
            if let Some(hint) = e.hint.take().filter(|h| !h.is_empty())
                && matches!(inv.args.pos(0), Some("check" | "screenshot"))
            {
                e.message.push_str(": ");
                e.message.push_str(&hint);
            }
            e.message = render::terminal_text(&e.message);
            if e.exit == Some(130) {
                return Err(e);
            }
            if inv.args.pos(0) == Some("screenshot")
                && (matches!(e.code, Code::UnknownOp | Code::Unavailable)
                    || e.code == Code::NotAllowed
                        && (e
                            .message
                            .starts_with("This operation requires a running service")
                            || e.message.starts_with("The selected service is unavailable")))
            {
                if e.code == Code::UnknownOp {
                    e.message = "unavailable: canvas screenshot requires a running renderer".into();
                }
                e.exit = Some(1);
            } else {
                e.exit = Some(2);
            }
            Err(e)
        }
    }
}
