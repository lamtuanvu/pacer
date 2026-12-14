//! Terminal-safe presentation of run operation results.
use serde_json::Value;
pub fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
pub fn suffix(value: &Value, key: &str) -> String {
    let v = s(value, key);
    if v.is_empty() {
        String::new()
    } else {
        format!("  {v}")
    }
}
fn safe(c: char) -> bool {
    !matches!(c, '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}' | '\u{200b}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{061c}' | '\u{2028}' | '\u{2029}' | '\u{e0000}'..='\u{e007f}')
}
pub fn text(value: &str) -> String {
    value
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || safe(*c))
        .collect()
}
fn line(value: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in value.chars() {
        if matches!(c, '\r' | '\n' | '\t') {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            space = false;
            if safe(c) {
                out.push(c);
            }
        }
    }
    out
}
pub fn terminal_json(value: &Value, pretty: bool) -> String {
    let json = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .unwrap_or_default();
    json.chars()
        .map(|c| {
            if ('\u{007f}'..='\u{009f}').contains(&c) {
                format!("\\u{:04x}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}
pub fn list(r: &Value) -> String {
    line(&format!(
        "{}  {}  {}@{}  {}{}{}",
        s(r, "id"),
        s(r, "status"),
        s(r, "workflow"),
        r["version"],
        r["priority"].as_str().unwrap_or("normal"),
        r["pausedReason"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map_or(String::new(), |v| format!("  paused:{v}")),
        suffix(r, "reason")
    ))
}
fn quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}
fn visit(row: &Value) -> i64 {
    s(row, "trigger")
        .strip_prefix("retry:")
        .and_then(|v| v.split(':').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| row["attempt"].as_i64().unwrap_or(1))
}
fn actions(rows: &[Value], row: &Value) -> (bool, bool) {
    if s(row, "status") != "failed" {
        return (false, false);
    }
    let same = |r: &&Value| r["stepId"] == row["stepId"] && r["branch"] == row["branch"];
    if rows
        .iter()
        .filter(same)
        .any(|r| r["attempt"].as_i64() > row["attempt"].as_i64())
    {
        return (false, false);
    }
    if row["branch"].is_string()
        && (!row["advancedAt"].is_null()
            || rows.iter().any(|r| {
                r["stepId"] == row["stepId"]
                    && r["branch"].is_null()
                    && r["attempt"].as_i64() == Some(visit(row))
            }))
    {
        return (false, false);
    }
    let spent = rows
        .iter()
        .filter(same)
        .filter(|r| {
            s(r, "status") == "failed"
                && !r["advancedAt"].is_null()
                && (row["branch"].is_null() || visit(r) == visit(row))
                && rows.iter().any(|later| {
                    later["stepId"] == r["stepId"]
                        && later["branch"] == r["branch"]
                        && later["attempt"].as_i64() > r["attempt"].as_i64()
                        && (row["branch"].is_null() || visit(later) == visit(row))
                })
        })
        .count();
    (spent < 3, row["skipBlockedByPublish"] == false)
}
fn escaped(value: &str) -> String {
    value.chars().map(|c| match c {'\\'=>"\\\\".into(),'\r'=>"\\r".into(),'\n'=>"\\n".into(),'\t'=>"\\t".into(), c if matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{2064}'|'\u{2066}'..='\u{2069}'|'\u{feff}'|'\u{061c}')=>format!("\\u{:04X}",c as u32),c=>c.to_string()}).collect()
}
pub fn show(got: &Value, questions: &Value) -> String {
    let run = &got["run"];
    let rows = got["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut out = vec![line(&format!(
        "{}  {}@{}  {}{}",
        s(run, "id"),
        s(run, "workflow"),
        run["version"],
        s(run, "status"),
        suffix(run, "reason")
    ))];
    for step in rows {
        let attempt = step["attempt"].as_i64().unwrap_or(1);
        let label = format!(
            "{}{}{}",
            s(step, "stepId"),
            if attempt > 1 {
                format!("#{attempt}")
            } else {
                String::new()
            },
            step["branch"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map_or(String::new(), |b| format!("/{b}"))
        );
        let review = step["status"] == "waiting"
            && !s(step, "taskId").is_empty()
            && !step["result"].is_null()
            && step["result"].get("childRunId").is_none();
        let status = if review {
            "waiting for review"
        } else {
            s(step, "status")
        };
        out.push(line(&format!(
            "{label}  {status}  {}{}",
            step["taskId"].as_str().unwrap_or("-"),
            suffix(step, "error")
        )));
        if step["routing"].is_object() {
            out.push(line(&format!(
                "  routing  {}  {}",
                step["routing"]["chosen"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("none"),
                s(&step["routing"], "why")
            )));
        }
    }
    let decision = got["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|d| matches!(s(d, "kind"), "session_fallback" | "session_gone"));
    let session = [
        if !s(run, "sessionId").is_empty() {
            format!("session {}", s(run, "sessionId"))
        } else {
            String::new()
        },
        decision
            .map(|d| s(d, "reason").to_owned())
            .unwrap_or_default(),
    ]
    .into_iter()
    .filter(|v| !v.is_empty())
    .collect::<Vec<_>>()
    .join("  ");
    if !session.is_empty() {
        out.push(session);
    }
    if !matches!(s(run, "status"), "running" | "waiting") {
        return out.join("\n");
    }
    for q in questions.as_array().into_iter().flatten() {
        let who = if q["answerer"] == "person" {
            "waits on you"
        } else {
            "waits on the planner"
        };
        out.push(format!(
            "question {}  step {}  {who}",
            s(q, "id"),
            s(q, "stepId")
        ));
        out.push(format!(
            "  {}",
            s(q, "text")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        ));
        let answer = if q["answerType"] == "approve_revise" {
            "approve|revise [--note <text>]"
        } else {
            "\"<answer>\""
        };
        out.push(format!(
            "  answer: pacer answer {} {answer}",
            quote(s(q, "id"))
        ));
        if got["pendingApproval"]["stepId"] == q["stepId"] {
            out.push(format!(
                "  full plan: pacer run show {} --json",
                quote(s(run, "id"))
            ));
        }
    }
    for step in rows {
        let (retry, skip) = actions(rows, step);
        if !retry && !skip {
            continue;
        }
        let branch = step["branch"].as_str();
        let label = format!(
            "{}{}",
            s(step, "stepId"),
            branch.map_or(String::new(), |b| format!("/{}", escaped(b)))
        );
        if branch.is_some_and(|b| b.chars().any(|c| !safe(c))) {
            out.push(format!("failed step {label}: retry/skip command omitted — branch name contains characters that terminal sanitising would change"));
            continue;
        }
        let tail = format!(
            "{} {}{}",
            quote(s(run, "id")),
            quote(s(step, "stepId")),
            branch.map_or(String::new(), |b| format!(" --branch {}", quote(b)))
        );
        let mut cmds = Vec::new();
        if retry {
            cmds.push(format!("pacer step retry {tail}"));
        }
        if skip {
            cmds.push(format!(
                "{}pacer step skip {tail}",
                if branch.is_some() && !s(step, "error").starts_with("review") {
                    "dismiss failure: "
                } else {
                    ""
                }
            ));
        }
        out.push(format!("failed step {label}: {}", cmds.join("  or  ")));
    }
    let hold = &got["publicationHold"];
    if hold.is_object() {
        let stop_id = s(&hold["action"]["params"], "id");
        let held_id = s(&hold["run"], "id");
        let stop_name = s(hold, "stopName");
        let held_name = s(&hold["run"], "name");
        let detail = if stop_id != s(run, "id") && !held_name.is_empty() {
            format!(" (stops \"{stop_name}\" and this chosen workflow)")
        } else if stop_id == s(run, "id") && held_id != s(run, "id") && !held_name.is_empty() {
            format!(" (stops \"{stop_name}\" and chosen workflow \"{held_name}\")")
        } else {
            String::new()
        };
        out.push(format!(
            "publishing was approved but did not happen: stop with pacer run stop {}{detail}",
            quote(stop_id)
        ));
    }
    text(&out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_publication_eligibility_never_offers_skip() {
        let mut row = serde_json::json!({"stepId":"pick","attempt":1,"status":"failed"});
        assert_eq!(actions(&[row.clone()], &row), (true, false));
        row["skipBlockedByPublish"] = serde_json::json!(true);
        assert_eq!(actions(&[row.clone()], &row), (true, false));
        row["skipBlockedByPublish"] = serde_json::json!(false);
        assert_eq!(actions(&[row.clone()], &row), (true, true));
    }
}
