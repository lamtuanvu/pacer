//! Executor questions and the assistant's one-shot question, over existing ops.
use super::run::{call, terminal_json, text};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Flag, Kind},
};
use serde_json::{Value, json};
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("scope", "<scope>", "assistant scope"),
    Flag::valued("type", "<kind>", "answer kind"),
    Flag {
        repeatable: true,
        ..Flag::valued("option", "<value>", "answer option")
    },
    Flag::valued("recommend", "<value>", "recommended answer"),
    Flag {
        kind: Kind::OptionalValue {
            default: "step",
            choices: &["step", "branch", "nothing"],
        },
        ..Flag::valued("blocks", "[step|branch|nothing]", "what waits")
    },
    Flag::valued("artifact", "<id>", "artifact"),
    Flag::valued("step", "<id>", "step"),
    Flag::valued("attempt", "<n>", "attempt"),
];
fn execute(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let p = inv.args.positionals.clone();
    let question = p
        .first()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| CliError::invalid("usage: pacer ask \"<one question>\""))?;
    if p.len() != 1 {
        return Err(CliError::invalid("usage: pacer ask \"<one question>\""));
    }
    let structured = [
        "type",
        "option",
        "recommend",
        "blocks",
        "artifact",
        "step",
        "attempt",
    ]
    .iter()
    .any(|f| inv.args.has(f));
    if structured {
        let kind=inv.args.flag("type").filter(|v|!v.is_empty()).ok_or_else(||CliError::invalid("usage: pacer ask --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] \"<text>\""))?;
        let mut params = json!({"text":question,"answerType":kind,"blocks":inv.args.flag("blocks").unwrap_or("step")});
        let options: Vec<_> = inv
            .args
            .all("option")
            .into_iter()
            .filter(|v| !v.is_empty())
            .map(|v| json!({"value":v}))
            .collect();
        if !options.is_empty() {
            params["options"] = json!(options);
        }
        for (f, k) in [
            ("recommend", "recommended"),
            ("artifact", "artifact"),
            ("step", "stepId"),
        ] {
            if let Some(v) = inv.args.flag(f).filter(|v| !v.is_empty()) {
                params[k] = json!(v);
            }
        }
        if let Some(v) = inv.args.flag("attempt") {
            let n = v
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| CliError::invalid("attempt must be a positive integer"))?;
            params["attempt"] = json!(n);
        }
        let r = call(inv, "question.ask", params)?;
        inv.io.line(&terminal_json(&r, false));
        return Ok(0);
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    if crate::caller_policy::executor_session(inv.env, &cwd) {
        if inv.args.has("json") || inv.args.has("scope") {
            return Err(CliError::invalid("usage: pacer ask \"<one question>\""));
        }
        let id = inv
            .env
            .vars
            .get("PACER_TASK_ID")
            .cloned()
            .unwrap_or_default();
        call(inv, "task.ask", json!({"id":id,"text":question}))?;
        inv.io
            .line("Question recorded; stop and wait for the answer.");
        return Ok(0);
    }
    let raw = inv.args.flag("scope").unwrap_or("dispatch");
    let scope = if raw == "dispatch" {
        json!({"kind":"dispatch","days":7})
    } else if let Some(id) = raw.strip_prefix("task:").filter(|s| !s.is_empty()) {
        json!({"kind":"task","id":id})
    } else if let Some(repo) = raw.strip_prefix("repo:").filter(|s| !s.is_empty()) {
        json!({"kind":"repo","repo":repo})
    } else {
        return Err(CliError::invalid(format!(
            "unknown scope \"{raw}\"; use dispatch, task:<id> or repo:<path>"
        )));
    };
    let started = call(
        inv,
        "assistant.ask",
        json!({"text":question,"scope":scope,"requestId":format!("cli-{}",uuid::Uuid::new_v4())}),
    )?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(130);
    let turn = loop {
        let turn = call(inv, "assistant.turn", json!({"turnId":started["turnId"]}))?;
        if turn["state"] != "running" {
            break turn;
        }
        if std::time::Instant::now() > until {
            inv.io.error_line("The assistant did not answer in time.");
            return Ok(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    let commands: Vec<_> = turn["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(equivalent)
        .collect();
    let done = turn["state"] == "done";
    if inv.args.has("json") {
        let mut result = turn.clone();
        result["commands"] = json!(commands);
        inv.io.line(&terminal_json(&result, false));
        return Ok(if done { 0 } else { 1 });
    }
    if !done {
        inv.io.error_line(
            turn["error"]
                .as_str()
                .unwrap_or(if turn["state"] == "cancelled" {
                    "The assistant was cancelled."
                } else {
                    "The assistant could not answer."
                }),
        );
        return Ok(1);
    }
    let mut out = vec![turn["answer"].as_str().unwrap_or_default().to_owned()];
    let citations: Vec<_> = turn["citations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| format!("  {}", c["label"].as_str().unwrap_or_default()))
        .collect();
    if !citations.is_empty() {
        out.extend([String::new(), "Sources:".into()]);
        out.extend(citations);
    }
    let proposals: Vec<_> = turn["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            equivalent(c).map(|command| {
                format!(
                    "  {command}    # {}",
                    c["summary"].as_str().unwrap_or_default()
                )
            })
        })
        .collect();
    if !proposals.is_empty() {
        out.extend([String::new(), "Proposed (not run):".into()]);
        out.extend(proposals);
    }
    inv.io.line(&text(&out.join("\n")));
    Ok(0)
}
fn equivalent(card: &Value) -> Option<String> {
    let p = &card["params"];
    let id = p["id"].as_str().unwrap_or_default();
    let quote = |v: &str| format!("'{}'", v.replace('\'', "'\\''"));
    let op = card["op"]
        .as_str()?
        .trim_start_matches("dispatch.")
        .trim_start_matches("task.");
    Some(match op {
        "retry" => format!(
            "pacer retry {id}{}",
            p["feedback"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map_or(String::new(), |v| format!(" --feedback {}", quote(v)))
        ),
        "stop" => format!("pacer stop {id}"),
        "answer" => format!(
            "pacer answer {id} {}",
            quote(p["text"].as_str().unwrap_or_default())
        ),
        "delegation.pause" => format!("pacer pause {}", p["for"].as_str().unwrap_or("undefined")),
        "delegation.resume" => "pacer resume".into(),
        "submit" => format!(
            "pacer delegate {} --repo {}",
            quote(p["goal"].as_str().unwrap_or_default()),
            quote(p["repo"].as_str().unwrap_or_default())
        ),
        _ => return None,
    })
}
pub fn ask(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match execute(inv) {
        Ok(code) => Ok(code),
        Err(e) if e.pass_to_core => Err(e),
        Err(e) => {
            inv.io.error_line(&text(&e.message));
            Ok(2)
        }
    }
}
