#![allow(clippy::unwrap_used)]
use super::*;
use crate::rows;
use pacer_cli_kit::args::{Parse, parse};

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn parsed(verb: &pacer_cli_kit::table::Verb, line: &str) -> Parse {
    parse(verb, &words(line))
}

#[test]
fn review_takes_the_flags_the_usage_lists_and_needs_an_id() {
    let Parse::Ok(args) = parsed(
        &rows::REVIEW,
        "t-1 --retry-on codex --note fine --kind debug --json",
    ) else {
        panic!("not parsed");
    };
    assert_eq!(args.flag("retry-on"), Some("codex"));
    assert_eq!(args.flag("kind"), Some("debug"));
    assert!(args.has("json") && !args.has("accept"));
    for verdict in ["--accept", "--reject", "--send-back"] {
        assert!(matches!(
            parsed(&rows::REVIEW, &format!("t-1 {verdict}")),
            Parse::Ok(_)
        ));
    }
    assert!(matches!(parsed(&rows::REVIEW, "--accept"), Parse::Usage(_)));
    // A flag that takes a value never swallows the next flag.
    assert!(matches!(
        parsed(&rows::REVIEW, "t-1 --retry-on"),
        Parse::Usage(_)
    ));
    assert!(matches!(
        parsed(&rows::REVIEW, "t-1 --accept --bogus"),
        Parse::Usage(_)
    ));
}

#[test]
fn request_review_bounds_expect_rev_to_a_safe_integer() {
    assert!(matches!(
        parsed(
            &rows::REQUEST_REVIEW,
            "t-1 --note why --expect-rev 3 --json"
        ),
        Parse::Ok(_)
    ));
    for bad in [
        "t-1 --expect-rev 0",
        "t-1 --expect-rev x",
        "t-1 --expect-rev 9007199254740992",
    ] {
        assert!(
            matches!(parsed(&rows::REQUEST_REVIEW, bad), Parse::Usage(_)),
            "{bad}"
        );
    }
    assert!(matches!(
        parsed(&rows::REQUEST_REVIEW, "--note x"),
        Parse::Usage(_)
    ));
}

#[test]
fn dismiss_takes_any_number_of_ids_but_at_least_one() {
    assert!(matches!(parsed(&rows::DISMISS, ""), Parse::Usage(_)));
    let Parse::Ok(args) = parsed(&rows::DISMISS, "t-1 t-2 t-3") else {
        panic!("not parsed");
    };
    assert_eq!(args.positionals, ["t-1", "t-2", "t-3"]);
}

#[test]
fn answer_takes_a_target_and_text_and_a_double_dash_ends_the_flags() {
    assert!(matches!(parsed(&rows::ANSWER, "t-1"), Parse::Usage(_)));
    assert!(matches!(
        parsed(&rows::ANSWER, "t-1 yes extra"),
        Parse::Usage(_)
    ));
    // The text of an answer may look like a flag after `--`.
    let Parse::Ok(args) = parsed(&rows::ANSWER, "--json -- q_abcdefghij --no") else {
        panic!("not parsed");
    };
    assert_eq!(args.positionals, ["q_abcdefghij", "--no"]);
    assert!(args.has("json"));
    let Parse::Ok(args) = parsed(&rows::ANSWER, "q_abcdefghij ok --note n --expect-rev 4") else {
        panic!("not parsed");
    };
    assert_eq!(
        (args.flag("note"), args.flag("expect-rev")),
        (Some("n"), Some("4"))
    );
}

#[test]
fn send_takes_an_id_a_message_and_force() {
    assert!(matches!(parsed(&rows::SEND, "t-1"), Parse::Usage(_)));
    let Parse::Ok(args) = parsed(&rows::SEND, "t-1 hello --force --json") else {
        panic!("not parsed");
    };
    assert!(args.has("force") && args.has("json"));
    assert_eq!(args.pos(1), Some("hello"));
}

#[test]
fn the_rows_keep_the_exit_codes_the_typescript_cli_gave() {
    // A refusal and an operation failure exit 2; a merge conflict exits 1.
    assert_eq!(rows::REVIEW.exit_code("merge conflict"), 1);
    assert_eq!(rows::REVIEW.exit_code("service_not_running"), 1);
    assert_eq!(rows::REVIEW.exit_code("conflict"), 2);
    assert_eq!(rows::DISMISS.exit_code("a task id is unknown"), 2);
    assert_eq!(rows::ANSWER.exit_code("not_found"), 2);
    assert_eq!(rows::SEND.exit_code("conflict"), 2);
}

#[test]
fn only_the_in_process_answers_that_need_a_service_say_so() {
    let front = CliError::new(Code::Unavailable, "task delegation requires a front door");
    let bridge = CliError::new(Code::Unavailable, "task review effects bridge unavailable");
    let other = CliError::new(Code::Unavailable, "no live worker");
    assert!(needs_service(&front) && needs_service(&bridge));
    assert!(!needs_service(&other));
    assert!(!needs_service(&CliError::new(
        Code::Conflict,
        "bridge unavailable"
    )));
    let said = map("reviewing a task")(bridge);
    assert_eq!(said.exit, Some(1));
    assert!(
        said.message
            .starts_with("service_not_running: reviewing a task needs")
    );
    assert_eq!(map("sending a message")(other).message, "no live worker");
}

#[test]
fn json_is_spelled_as_javascript_does() {
    let result = json!({"task": {"rev": 2.0, "at": 1.5}, "merge": null});
    assert_eq!(
        stringify(&result, None),
        r#"{"task":{"rev":2,"at":1.5},"merge":null}"#
    );
    assert!(stringify(&result, Some(2)).contains("\n  \"task\": {\n    \"rev\": 2,"));
}

/// `answer` sends the participant TypeScript's `localHuman` named: the person at a terminal,
/// never an agent, an orchestrator turn, a run-grant holder or a pipe.
#[test]
fn only_a_person_at_a_terminal_answers_as_the_human() {
    use pacer_cli_kit::{caller_policy::local_human, env::CliEnv};
    let env = |pairs: &[(&str, &str)]| {
        CliEnv::from_vars(
            std::iter::once(("HOME", "/nowhere"))
                .chain(pairs.iter().copied())
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        )
    };
    let cwd = std::path::Path::new("/nowhere");
    assert!(local_human(&env(&[]), cwd, true));
    assert!(!local_human(&env(&[]), cwd, false));
    for marked in [
        ("PACER_ROLE", "orchestrator"),
        ("PACER_RUN_GRANT", "grant"),
        ("CLAUDECODE", "1"),
        ("CODEX_THREAD_ID", "t"),
        ("PACER_PLANNER_SESSION", "p"),
    ] {
        assert!(!local_human(&env(&[marked]), cwd, true), "{marked:?}");
    }
}

/// The task as each read finds it, and what each send by a revision answers.
fn answered(reads: Vec<Value>, current: i64) -> (Result<Value, CliError>, Vec<Value>) {
    let mut reads = reads.into_iter();
    let shown = reads.next();
    let reads = std::cell::RefCell::new(reads);
    let mut sent = vec![];
    let result = answer_shown(
        shown,
        || reads.borrow_mut().next(),
        |rev| {
            sent.push(json!(rev));
            if rev == Some(&json!(current)) {
                Ok(json!("given"))
            } else {
                Err(CliError::new(Code::Conflict, "task changed"))
            }
        },
    );
    (result, sent)
}

#[test]
fn an_answer_follows_the_revision_only_while_its_question_is_open() {
    let at = |rev: i64, asks: &str| json!({"rev": rev, "question": {"text": asks, "at": 1.5}});
    let (given, sent) = answered(vec![at(4, "a?"), at(5, "a?")], 5);
    assert_eq!(given.unwrap(), "given");
    assert_eq!(sent, [json!(4), json!(5)]);
    let mut again = at(5, "a?");
    again["question"]["at"] = json!(2.5);
    let mut taken = at(5, "a?");
    taken["question"]["answer"] = json!("no");
    for other in [at(5, "b?"), again, taken, json!({"rev": 5}), at(4, "a?")] {
        let (refused, sent) = answered(vec![at(4, "a?"), other.clone()], 5);
        assert_eq!(refused.unwrap_err().message, "task changed", "{other}");
        assert_eq!(sent.len(), 1, "{other}");
    }
    // A task that never rests is refused in the end; one that could not be read is sent once.
    let (refused, sent) = answered((1..9).map(|n| at(n, "a?")).collect(), 99);
    assert!(refused.is_err());
    assert_eq!(sent.len(), ANSWER_TRIES);
    let (refused, sent) = answered(vec![], 1);
    assert!(refused.is_err());
    assert_eq!(sent, [Value::Null]);
}
