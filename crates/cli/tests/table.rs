//! Table invariants (command-line design, "Tests" 1) and the role matrix.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    env::CliEnv,
    roles::{Gate, RoleSet, gate},
    router::find,
    table::{Group, Op, Stage, VERBS},
};
use std::collections::{BTreeSet, HashMap};

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn env(pairs: &[(&str, &str)]) -> CliEnv {
    CliEnv::from_vars(
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect::<HashMap<_, _>>(),
    )
}

#[test]
fn paths_are_unique_and_rows_are_complete() {
    let mut seen = BTreeSet::new();
    for verb in VERBS {
        assert!(
            seen.insert(verb.path.to_vec()),
            "duplicate path {:?}",
            verb.path
        );
        assert!(!verb.summary.is_empty(), "{:?} has no summary", verb.path);
        assert!(!verb.path.is_empty());
        let mut names = BTreeSet::new();
        for flag in verb.flags {
            assert!(
                names.insert(flag.name),
                "{:?}: duplicate flag {}",
                verb.path,
                flag.name
            );
            if flag.kind != pacer_cli::table::Kind::Bool {
                assert!(
                    !flag.value.is_empty(),
                    "{:?}: --{} has no value name",
                    verb.path,
                    flag.name
                );
            }
        }
    }
}

#[test]
fn every_call_op_exists_in_the_catalog() {
    let catalog: serde_json::Value =
        serde_json::from_str(include_str!("../../server-ops/src/op_catalog.json")).unwrap();
    for verb in VERBS {
        if let Op::Call(name) = verb.op {
            assert!(
                catalog.get(name).is_some(),
                "{:?} calls unknown op {name}",
                verb.path
            );
        }
    }
}

/// Every top-level word the TypeScript CLI accepts today has a row (the table is complete from the
/// start, so help and the role gate cover verbs that still run in the core).
#[test]
fn every_current_verb_has_a_row() {
    const CURRENT: &[&str] = &[
        "status",
        "pause",
        "resume",
        "route",
        "project",
        "delegate",
        "wait",
        "review",
        "task",
        "dismiss",
        "tasks",
        "stop",
        "answer",
        "send",
        "retry",
        "clean",
        "report",
        "report-limit",
        "limits",
        "use",
        "strategy",
        "config",
        "dispatch",
        "attachment",
        "ask",
        "dashboard",
        "bench",
        "account",
        "runner",
        "executor",
        "plugin",
        "x",
        "orca",
        "install",
        "uninstall",
        "init",
        "setup",
        "doctor",
        "integrations",
        "update",
        "service",
        "desktop-update",
        "open",
        "self-repair",
        "session",
        "attach",
        "takeover",
        "watch",
        "msg",
        "tree",
        "question",
        "host",
        "machine",
        "discovery",
        "mcp",
        "run",
        "step",
        "workflow",
        "canvas",
        "api",
        "serve",
        "help",
        "version",
        "--version",
        "statusline",
        "session-start",
        "guard",
        "_activity",
        "_task-history",
        "_run",
        "_session",
        "_session-hook",
        "_attempt",
        "_attempt-exec",
        "--pacer-component-descriptor",
        "--pacer-identity",
        "--pacer-fixture-startup-cleanup",
        "--pacer-native-transport-test",
    ];
    for word in CURRENT {
        let probe = argv(&[word]);
        assert!(
            find(VERBS, &probe).is_some() || VERBS.iter().any(|v| v.path[0] == *word),
            "no row for `{word}`"
        );
    }
}

#[test]
fn matching_prefers_the_longest_path_and_allows_flags_before_the_subcommand() {
    let name = |words: &[&str]| find(VERBS, &argv(words)).map(|(v, rest)| (v.name(), rest));
    assert_eq!(
        name(&["tasks", "prune", "--dry-run"]).unwrap().0,
        "tasks prune"
    );
    assert_eq!(name(&["tasks", "t-1"]).unwrap().0, "tasks");
    assert_eq!(
        name(&["run", "--json", "show", "r1"]).unwrap().0,
        "run show"
    );
    assert_eq!(name(&["run", "start", "x"]).unwrap().0, "run start");
    assert_eq!(name(&["api", "--stdio"]).unwrap().0, "api --stdio");
    assert_eq!(name(&["api", "call", "task.list"]).unwrap().0, "api call");
    // `step` takes its subcommand strictly: a flag first is not a subcommand.
    assert_eq!(name(&["step", "--json", "result"]).unwrap().0, "step");
    assert!(name(&["frobnicate"]).is_none());
}

fn gate_of(e: &CliEnv, words: &[&str]) -> Gate {
    let (verb, rest) = find(VERBS, &argv(words)).unwrap();
    gate(e, verb, &rest)
}

#[test]
fn a_person_may_run_everything_listed() {
    let person = env(&[]);
    for verb in VERBS {
        assert!(verb.roles.has(RoleSet::PERSON), "{:?}", verb.path);
        let words: Vec<&str> = verb.path.to_vec();
        assert_eq!(gate_of(&person, &words), Gate::Allow, "{:?}", verb.path);
    }
}

#[test]
fn work_grant_runs_only_the_scoped_verbs() {
    let e = env(&[("PACER_WORK_GRANT", "pwg_x")]);
    for allowed in [
        &["dispatch", "list"][..],
        &["mcp"],
        &["api", "call", "x"],
        &["review", "t"],
        &["x", "p", "c"],
        &["step", "result"],
        &["run", "show", "r"],
        &["workflow", "list"],
        &["ask", "--type", "q"],
        // The canvas commands a design step's prompts use (`isGrantCanvasCommand`).
        &["canvas", "open", "."],
        &["canvas", "create", ".", "--name", "x"],
        &["canvas", "show", "p"],
        &["canvas", "boards", "p"],
        &["canvas", "board", "get", "p", "b"],
        &["canvas", "board", "set", "p", "b"],
        &["canvas", "findings", "p"],
        &["canvas", "check", "p"],
        &["canvas", "screenshot", "p", "b"],
        &["canvas", "attach", "p"],
        &["canvas", "detach", "p"],
        &["canvas", "comments", "p"],
        &["canvas", "reply", "t", "x"],
        &["canvas", "addressed", "t"],
        &["canvas", "wait", "p"],
    ] {
        assert_eq!(gate_of(&e, allowed), Gate::Allow, "{allowed:?}");
    }
    for refused in [
        // Never a comment of its own, sending, closing, restoring, export, settings or kinds; a
        // flag before the subcommand is not one the gate reads.
        &["canvas"][..],
        &["canvas", "list"],
        &["canvas", "board", "remove", "p", "b"],
        &["canvas", "board"],
        &["canvas", "comment", "p", "b", "x"],
        &["canvas", "send", "p"],
        &["canvas", "close", "p"],
        &["canvas", "restore", "p", "b", "h"],
        &["canvas", "export", "p", "--out", "d"],
        &["canvas", "set", "p"],
        &["canvas", "kinds"],
        &["canvas", "resolve", "t"],
        &["canvas", "--json", "show", "p"],
        &["tasks"][..],
        &["delegate"],
        &["status"],
        &["help"],
        &["run", "start"],
        &["step", "skip"],
        &["ask", "what"],
        &["serve"],
    ] {
        assert!(
            matches!(gate_of(&e, refused), Gate::Refuse(m) if m.contains("work grants only allow")),
            "{refused:?}"
        );
    }
    // The installed planner hooks succeed silently instead of blocking the user's agent.
    assert_eq!(gate_of(&e, &["statusline"]), Gate::Silent);
    assert_eq!(gate_of(&e, &["status", "--hook", "codex"]), Gate::Silent);
    assert_eq!(
        gate_of(&e, &["msg", "hook", "stop", "--planner", "codex"]),
        Gate::Silent
    );
    // A planner the hook table does not know is a refusal, not a silent pass.
    assert!(matches!(
        gate_of(&e, &["msg", "hook", "stop", "--planner", "cursor"]),
        Gate::Refuse(_)
    ));
    // The guard keeps its policy under a grant; strict mode needs the enforcement token.
    assert_eq!(
        gate_of(&e, &["guard", "--planner", "claude-code"]),
        Gate::Allow
    );
    assert!(matches!(
        gate_of(
            &env(&[
                ("PACER_WORK_GRANT", "g"),
                ("PACER_ENFORCEMENT_MODE", "strict")
            ]),
            &["guard", "--planner", "claude-code"]
        ),
        Gate::Refuse(_)
    ));
    assert_eq!(
        gate_of(
            &env(&[
                ("PACER_WORK_GRANT", "g"),
                ("PACER_ENFORCEMENT_MODE", "strict"),
                ("PACER_ENFORCEMENT_TOKEN", "t")
            ]),
            &["guard", "--planner", "claude-code"]
        ),
        Gate::Allow
    );
}

#[test]
fn orchestrator_runs_only_its_list_and_never_delegate() {
    for e in [
        env(&[("PACER_ROLE", "orchestrator")]),
        env(&[("PACER_RUN_GRANT", "prg_x")]),
    ] {
        for allowed in [
            &["review", "t"][..],
            &["stop", "t"],
            &["step", "result"],
            &["step", "skip"],
            &["run", "decide"],
            &["run", "sync"],
            &["run", "show"],
            &["workflow", "validate"],
            &["answer", "t", "x"],
            &["question", "get"],
            &["ask", "q"],
            &["api", "list"],
            &["mcp"],
        ] {
            assert_eq!(gate_of(&e, allowed), Gate::Allow, "{allowed:?}");
        }
        for refused in [
            &["delegate"][..],
            &["run", "start"],
            &["run", "cleanup"],
            &["tasks"],
            &["workflow", "add"],
            &["send", "t", "m"],
        ] {
            assert!(
                matches!(gate_of(&e, refused), Gate::Refuse(m) if m.contains("orchestrator role only allows")),
                "{refused:?}"
            );
        }
    }
}

#[test]
fn assistant_grant_runs_only_mcp() {
    let e = env(&[("PACER_ASSISTANT_GRANT", "pag_x")]);
    assert_eq!(gate_of(&e, &["mcp"]), Gate::Allow);
    assert!(matches!(gate_of(&e, &["tasks"]), Gate::Refuse(m) if m.contains("assistant grant")));
}

#[test]
fn report_plumbing_is_exempt_only_with_its_proof() {
    let with = env(&[
        ("PACER_WORK_GRANT", "g"),
        ("PACER_RUN_DIR", "/r"),
        ("PACER_REPORT_TOKEN", "t"),
    ]);
    assert_eq!(gate_of(&with, &["report"]), Gate::Allow);
    let without = env(&[("PACER_WORK_GRANT", "g"), ("PACER_RUN_DIR", "/r")]);
    assert!(matches!(gate_of(&without, &["report"]), Gate::Refuse(_)));
}

// W9 handlers call the service caller policy before any connection or token read.
// Every other native surface must still avoid these stored-identity marks.
#[test]
fn native_worker_and_participant_marks_have_verified_adapters() {
    for verb in VERBS {
        if matches!(verb.stage, Stage::Native)
            && (verb.roles.has(RoleSet::STEP_WORKER) || verb.roles.has(RoleSet::PARTICIPANT))
        {
            assert!(
                matches!(
                    verb.path,
                    ["ask"]
                        | ["run", "show" | "list" | "artifact"]
                        | ["step", "result" | "artifact"]
                        | ["workflow", "list" | "validate"]
                ),
                "{:?} lacks a verified workflow adapter",
                verb.path
            );
        }
    }
}

// TypeScript reads the orchestrator's write subcommands from the first word (`run decide`), and
// only the reads from the first word that is not a flag.
#[test]
fn an_orchestrator_write_subcommand_must_come_first() {
    let e = env(&[("PACER_ROLE", "orchestrator")]);
    for write in ["decide", "choose", "submit-graph", "sync", "publish"] {
        assert_eq!(gate_of(&e, &["run", write, "r1"]), Gate::Allow, "{write}");
        assert!(
            matches!(
                gate_of(&e, &["run", "--json", write, "r1"]),
                Gate::Refuse(_)
            ),
            "run --json {write} must be refused"
        );
    }
    for read in ["show", "list"] {
        assert_eq!(gate_of(&e, &["run", "--json", read]), Gate::Allow, "{read}");
    }
    let person = env(&[]);
    assert_eq!(
        gate_of(&person, &["run", "--json", "decide", "r1"]),
        Gate::Allow
    );
}

/// S1.16 exit: every core-loop row has a Rust handler, except the two whose owners come later.
/// `strategy build` opens a planning terminal (S5) and `dashboard` is the terminal dashboard
/// (command-line design, A1: retired when the TypeScript core goes). They still hand over to the
/// core with it on and exit 69 with it off.
#[test]
fn every_core_loop_row_is_native_but_two() {
    let still_core: Vec<String> = VERBS
        .iter()
        .filter(|v| v.group == Group::CoreLoop && v.stage == Stage::Core)
        .map(|v| v.name())
        .collect();
    assert_eq!(still_core, ["strategy build", "dashboard"]);
    // A native row either has a handler or is answered before the router (`status --line`).
    for verb in VERBS.iter().filter(|v| v.group == Group::CoreLoop) {
        if verb.stage == Stage::Native {
            assert!(
                verb.run.is_some() || matches!(verb.path, ["status"]),
                "{:?} is native with no handler",
                verb.path
            );
        }
    }
}
