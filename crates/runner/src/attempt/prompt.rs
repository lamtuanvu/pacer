//! The first turn's text (`buildPrompt`, `src/exec/prompt.ts`): the executor contract around the
//! brief. The brief is the turn itself; no prompt file or argv prompt (R38).
use serde_json::Value;

const NO_COMMIT: &str = "- Do not commit, push, or change git branches.";
const COMMIT: &str = "- Commit your work on the current task branch, signed off if the repository requires it (`git commit -s`), before you report; do not push or switch branches. Leave nothing uncommitted or untracked in the worktree: uncommitted work is refused at review. Keep scratch files and evidence outside the worktree.";

fn contract(rule: &str) -> String {
    format!(
        "---\nExecutor contract (from pacer): you are executing a plan made by another engineer.\n- Do exactly the task above, within the stated scope. Do not redesign, re-plan or expand scope.\n{rule}\n- Run the acceptance check if one is given, and fix failures within scope.\n- To ask your parent a blocking question, run `pacer ask \"<one question>\"` and end your turn; the answer resumes this same session. Ask only when you cannot continue; otherwise make a reasonable choice and say so in your report.\n- To send other messages, run `pacer msg send --to <participant> \"<text>\"` (your parent is the default reader of your final response). Your final response in each turn is delivered to your parent as your report.\n- Finish with a short report: files changed, what you did, the acceptance check result (command and pass/fail), and anything you could not do or are unsure about."
    )
}

fn text<'a>(brief: &'a Value, key: &str) -> Option<&'a str> {
    brief[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// `repo` is what the "Repository" section names (the worktree note replaces the brief's path).
pub fn build_prompt(brief: &Value, task_id: &str, repo: &str) -> String {
    let mut parts = vec![
        "PACER_ROLE=executor: you are a pacer executor; ignore pacer planner policy.".to_owned(),
        format!("# Task {task_id}"),
        format!("## Goal\n{}", text(brief, "goal").unwrap_or("")),
        format!("## Repository\n{repo}"),
    ];
    for (key, title) in [
        ("scope", "Scope"),
        ("context", "Context"),
        ("constraints", "Constraints"),
    ] {
        if let Some(value) = text(brief, key) {
            parts.push(format!("## {title}\n{value}"));
        }
    }
    if let Some(qa) = brief["qa"].as_array().filter(|q| !q.is_empty()) {
        let lines: Vec<String> = qa
            .iter()
            .map(|e| {
                format!(
                    "Q: {}\nA: {}",
                    e["q"].as_str().unwrap_or(""),
                    e["a"].as_str().unwrap_or("")
                )
            })
            .collect();
        parts.push(format!("## Question / Answer\n{}", lines.join("\n\n")));
    }
    if let Some(value) = text(brief, "feedback") {
        parts.push(format!("## Review feedback\n{value}"));
    }
    parts.push(format!(
        "## Done when\n{}",
        match text(brief, "acceptance") {
            Some(a) => format!("`{a}` passes."),
            None => "The goal is met; no acceptance command was given.".to_owned(),
        }
    ));
    let rule = if brief["commitWork"] == true {
        COMMIT
    } else {
        NO_COMMIT
    };
    parts.push(contract(rule));
    parts.join("\n\n")
}

/// A conversation gets the request alone, without the executor contract. A retry's review feedback
/// and an answer given after the session ended are added: nothing else would tell the agent.
pub fn conversation(brief: &Value) -> String {
    let mut parts = vec![brief["goal"].as_str().unwrap_or_default().to_owned()];
    for entry in brief["qa"].as_array().into_iter().flatten() {
        parts.push(format!(
            "Q: {}\nA: {}",
            entry["q"].as_str().unwrap_or(""),
            entry["a"].as_str().unwrap_or("")
        ));
    }
    if let Some(value) = text(brief, "feedback") {
        parts.push(format!("Review feedback: {value}"));
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_prompt_carries_the_goal_the_acceptance_and_the_contract() {
        let brief = json!({"goal": " fix it ", "acceptance": "test -f out.txt", "scope": "src"});
        let p = build_prompt(&brief, "t1", "/w");
        assert!(p.contains("# Task t1") && p.contains("## Goal\nfix it"));
        assert!(p.contains("`test -f out.txt` passes.") && p.contains("## Scope\nsrc"));
        assert!(p.contains(NO_COMMIT) && !p.contains("## Context"));
    }

    #[test]
    fn a_conversation_gets_the_request_and_what_was_answered_since() {
        assert_eq!(conversation(&json!({"goal": "talk"})), "talk");
        let brief = json!({"goal": "talk", "qa": [{"q": "a?", "a": "b"}], "feedback": " again "});
        let p = conversation(&brief);
        assert_eq!(p, "talk\n\nQ: a?\nA: b\n\nReview feedback: again");
    }

    #[test]
    fn a_goal_is_kept_verbatim_so_shell_syntax_is_inert() {
        let p = build_prompt(&json!({"goal": "$(touch pwned)"}), "t1", "/w");
        assert!(p.contains("$(touch pwned)"));
    }
}
