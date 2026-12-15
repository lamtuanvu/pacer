#![allow(clippy::unwrap_used)]
//! S1.16.6 exit: every core-loop command form runs through the real binary with the core off.
//!
//! The list below is the harness's CLI coverage. For each form it names the exit code the
//! Rust verb gives against a running service in a temporary home with stub agents; the test
//! fails when a form exits 69 ("not available in this build yet"), is refused as an unknown
//! command, or panics. A second test reads the help the binary prints and fails when a
//! core-loop entry, or a subcommand of a verb that has some, has no form here, so a new form
//! cannot ship without a line in this list. `strategy build` and `dashboard` are the two
//! core-loop rows that still hand over to the core (owners S5 and the terminal dashboard);
//! they are pinned separately.
use pacer_acceptance::{Opts, Sandbox, Service};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

/// One form: the arguments (`$REPO` is the sandbox repository) and its exit code.
type Form = (&'static [&'static str], i32);

/// The core-loop forms, in help order. The codes are what the Rust verbs give for these
/// arguments; a form that needs a task, a grant or a prior step is run against an id that does
/// not exist, and its refusal is the answer being pinned (exit 2, or 1 for a service refusal).
const FORMS: &[Form] = &[
    (&["status"], 0),
    (&["status", "--json"], 0),
    (&["status", "--line"], 0),
    (&["status", "--line", "--json"], 0),
    (&["status", "--line", "--width", "40", "--no-color"], 0),
    (&["status", "--hook", "codex"], 0),
    (&["pause", "1h"], 0),
    (&["resume"], 0),
    (&["route"], 0),
    (&["route", "--json"], 0),
    (&["route", "debug", "--json"], 0),
    (&["route", "--explain", "--goal", "say hello"], 0),
    (
        &[
            "route",
            "--explain",
            "--goal",
            "say hello",
            "--via",
            "dispatch",
            "--json",
        ],
        0,
    ),
    (&["project", "strategy", "list"], 0),
    (&["project", "strategy", "list", "--json"], 0),
    (
        &[
            "project",
            "strategy",
            "set",
            "--repo",
            "$REPO",
            "--executors",
            "codex",
        ],
        0,
    ),
    (&["project", "strategy", "show", "--repo", "$REPO"], 0),
    (&["project", "strategy", "remove", "--repo", "$REPO"], 0),
    (&["delegate"], 2),
    (
        &[
            "delegate",
            "--goal",
            "say hello",
            "--repo",
            "$REPO",
            "--force",
        ],
        0,
    ),
    (
        &[
            "delegate", "--goal", "say hi", "--repo", "$REPO", "--force", "--json",
        ],
        0,
    ),
    (&["wait", "t_nope", "--timeout", "1"], 2),
    (&["wait", "t_nope", "--timeout", "1", "--json"], 2),
    (&["review", "t_nope", "--accept"], 2),
    (&["review", "t_nope", "--reject", "--json"], 2),
    (&["review", "t_nope", "--send-back", "--note", "again"], 2),
    (&["review", "t_nope", "--retry-on", "codex"], 2),
    (
        &["task", "request-review", "t_nope", "--note", "please look"],
        2,
    ),
    (&["dismiss", "t_nope"], 2),
    (&["tasks"], 0),
    (&["tasks", "--all", "--json"], 0),
    (&["tasks", "--include-run-steps"], 0),
    (&["tasks", "t_nope"], 2),
    (&["tasks", "prune", "--dry-run"], 0),
    (&["tasks", "prune", "--dry-run", "--json"], 0),
    (&["tasks", "restore", "t_nope"], 2),
    (&["stop", "t_nope"], 2),
    (&["stop", "t_nope", "--json"], 2),
    (&["answer", "t_nope", "yes"], 2),
    (&["send", "t_nope", "hello"], 2),
    (&["retry", "t_nope"], 2),
    (&["retry", "t_nope", "--executor", "codex", "--json"], 2),
    (&["clean", "--dry-run"], 0),
    (&["clean", "--dry-run", "--json"], 0),
    (&["clean", "--force"], 0),
    (
        &[
            "report",
            "--task",
            "t_nope",
            "--outcome",
            "done",
            "--summary",
            "x",
        ],
        2,
    ),
    (&["report-limit", "codex", "--until", "4102444800"], 0),
    (&["limits", "check"], 0),
    (&["limits", "check", "--json"], 0),
    (&["limits", "refresh"], 0),
    (&["limits", "refresh", "codex", "--json"], 0),
    (&["use", "default"], 0),
    (&["strategy", "list"], 0),
    (&["strategy", "show", "default"], 0),
    (&["strategy", "preview"], 0),
    (
        &[
            "strategy", "save", "forms", "--from", "default", "--reason", "forms",
        ],
        0,
    ),
    (&["strategy", "use", "default"], 0),
    (&["strategy", "rm", "forms"], 0),
    (&["config", "get"], 0),
    (&["config", "get", "planner", "--json"], 0),
    (&["config", "set", "execution.backend", "direct"], 0),
    (&["config", "migrate"], 0),
    (
        &["dispatch", "preview", "--repo", "$REPO", "--goal", "x"],
        0,
    ),
    (
        &[
            "dispatch", "preview", "--repo", "$REPO", "--goal", "x", "--json",
        ],
        0,
    ),
    (
        &[
            "dispatch", "submit", "--repo", "$REPO", "--goal", "x", "--json",
        ],
        0,
    ),
    (
        &["dispatch", "child", "--goal", "x", "--request-id", "r1"],
        2,
    ),
    (&["dispatch", "list"], 0),
    (&["dispatch", "list", "--json", "--state", "queued"], 0),
    (&["dispatch", "tree", "--id", "t_nope"], 2),
    (&["dispatch", "events", "--id", "t_nope"], 2),
    (&["dispatch", "wait", "--id", "t_nope", "--timeout", "1"], 2),
    (&["dispatch", "review", "--id", "t_nope", "--accept"], 2),
    (
        &["dispatch", "retry", "--id", "t_nope", "--request-id", "r1"],
        2,
    ),
    (
        &[
            "dispatch",
            "answer",
            "--id",
            "t_nope",
            "--request-id",
            "r1",
            "--text",
            "yes",
        ],
        2,
    ),
    (&["dispatch", "stop", "--id", "t_nope"], 2),
    (
        &[
            "dispatch",
            "dependencies",
            "--id",
            "t_nope",
            "--expect-rev",
            "1",
        ],
        2,
    ),
    (
        &[
            "dispatch",
            "waive",
            "--id",
            "t_nope",
            "--dependency",
            "d",
            "--reason",
            "r",
            "--expect-rev",
            "1",
        ],
        2,
    ),
    (&["dispatch", "models"], 0),
    (&["dispatch", "refresh"], 0),
    (&["dispatch", "analytics"], 0),
    (&["dispatch", "enforcement", "--repo", "$REPO"], 0),
    (
        &[
            "dispatch",
            "probe",
            "--repo",
            "$REPO",
            "--executor",
            "codex",
        ],
        0,
    ),
    (&["dispatch", "learning-reset", "--repo", "$REPO"], 0),
    (&["attachment", "list", "--draft", "d1"], 1),
    (&["ask"], 2),
    (&["help"], 0),
    (&["help", "dispatch"], 0),
    (&["help", "tasks", "prune"], 0),
    (&["tasks", "--help"], 0),
    (&["dispatch", "--help"], 2),
];

/// The verbs whose help lists subcommands: each must have one form per subcommand.
const SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("limits", &["check", "refresh"]),
    ("config", &["get", "set", "migrate"]),
    ("tasks", &["prune", "restore"]),
    ("project", &["strategy"]),
    (
        "strategy",
        &["list", "show", "preview", "save", "use", "rm"],
    ),
    (
        "dispatch",
        &[
            "preview",
            "submit",
            "child",
            "list",
            "tree",
            "events",
            "wait",
            "review",
            "retry",
            "answer",
            "stop",
            "dependencies",
            "waive",
            "models",
            "refresh",
            "analytics",
            "enforcement",
            "probe",
            "learning-reset",
        ],
    ),
];

fn sandbox() -> (Sandbox, Service) {
    let mut sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb.stub("claude", pacer_acceptance::Recipe::Ok);
    sb.stub("codex", pacer_acceptance::Recipe::Ok);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

#[test]
fn every_core_loop_form_runs_natively() {
    let (sb, _service) = sandbox();
    let repo = sb.repo().to_string_lossy().into_owned();
    let mut wrong = Vec::new();
    for (args, want) in FORMS {
        let args: Vec<String> = args
            .iter()
            .map(|a| {
                if *a == "$REPO" {
                    repo.clone()
                } else {
                    (*a).to_owned()
                }
            })
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = sb.cli(&args);
        let text = format!("{}{}", out.stdout, out.stderr);
        let handed_over = out.code == 69
            || text.contains("not available in this build")
            || text.contains("unknown command")
            || text.contains("panicked");
        if handed_over || out.code != *want {
            wrong.push(format!(
                "pacer {}: exit {} (want {want}){}\n{}",
                args.join(" "),
                out.code,
                if handed_over {
                    ", not answered natively"
                } else {
                    ""
                },
                text.lines().take(3).collect::<Vec<_>>().join("\n")
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// The two core-loop rows that still need the core: with it off they say so and exit 69, and the
/// help still lists them.
#[test]
fn the_two_rows_owned_later_still_exit_69() {
    let (sb, _service) = sandbox();
    for args in [&["strategy", "build"][..], &["dashboard"][..]] {
        let out = sb.cli(args);
        assert_eq!(out.code, 69, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr.contains("not available in this build yet"),
            "{}",
            out.stderr
        );
    }
    let help = sb.cli(&["help"]).stdout;
    assert!(help.contains("strategy build ["), "{help}");
    assert!(help.contains("dashboard ["), "{help}");
}

/// A core-loop entry of the help, or a subcommand of one, with no form in the list fails here.
#[test]
fn the_form_list_covers_every_core_loop_entry_of_the_help() {
    let (sb, _service) = sandbox();
    let help = sb.cli(&["help"]).stdout;
    let block: Vec<&str> = help
        .lines()
        .skip_while(|l| *l != "Core loop")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect();
    assert!(block.len() > 20, "{help}");
    let ran = |words: &[&str]| FORMS.iter().any(|(args, _)| args.starts_with(words));
    // `strategy build` and `dashboard` are pinned by the test above.
    let later = ["strategy build", "dashboard"];
    let mut missing = Vec::new();
    for line in block
        .iter()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
    {
        let words: Vec<&str> = line
            .split_whitespace()
            .take_while(|w| !w.starts_with(['[', '<', '-']))
            .collect();
        let verb = words.first().copied().unwrap_or("");
        let name = words.iter().copied().take(2).collect::<Vec<_>>().join(" ");
        if later.iter().any(|l| name.starts_with(l)) {
            continue;
        }
        if !ran(&[verb]) {
            missing.push(format!("no form for `{verb}`"));
        }
    }
    for (verb, subs) in SUBCOMMANDS {
        for sub in *subs {
            if !ran(&[verb, sub]) {
                missing.push(format!("no form for `{verb} {sub}`"));
            }
        }
    }
    // The dispatch subcommands the help names are the ones listed above.
    let dispatch_line = block
        .iter()
        .find(|l| l.trim_start().starts_with("dispatch "))
        .unwrap();
    let named = dispatch_line.split_whitespace().nth(1).unwrap();
    let subs = SUBCOMMANDS
        .iter()
        .find(|(v, _)| *v == "dispatch")
        .unwrap()
        .1;
    assert_eq!(
        named.split('|').collect::<Vec<_>>(),
        subs,
        "{dispatch_line}"
    );
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
