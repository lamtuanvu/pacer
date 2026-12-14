//! C7 scenarios: help, version, the strategy verbs and the retired verbs, through the real binary
//! with the core off, a temporary home and no service (the verbs run in process).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";
const GOLDEN_HELP: &str = include_str!("../../cli/tests/golden/help.txt");

fn sandbox() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb
}

// 1. `pacer --help`, `-h` and `help` print the generated top-level help, byte for byte the golden
// text, exit 0. A verb's `--help` equals `help <verb>`.
#[test]
fn help_is_the_generated_text_in_every_spelling() {
    let sb = sandbox();
    for args in [&["--help"][..], &["-h"], &["help"]] {
        let out = sb.cli(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.stderr);
        assert_eq!(out.stdout, GOLDEN_HELP, "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}: {}", out.stderr);
    }
    let direct = sb.cli(&["pause", "--help"]);
    let via_help = sb.cli(&["help", "pause"]);
    assert_eq!(direct.code, 0);
    assert_eq!(direct.stdout, via_help.stdout);
    assert!(direct.stdout.starts_with("usage: pacer pause <for>\n"));
}

/// `help strategy` and `help project` print what `strategy --help` and `project --help` print.
#[test]
fn help_of_a_family_root_matches_its_help_flag() {
    let sb = sandbox();
    for family in ["strategy", "project"] {
        let direct = sb.cli(&[family, "--help"]);
        let via = sb.cli(&["help", family]);
        assert_eq!((direct.code, via.code), (0, 0));
        assert_eq!(direct.stdout, via.stdout, "{family}");
        assert!(direct.stdout.starts_with(&format!("usage: pacer {family}")));
    }
}

/// Help answered from the table also covers a verb that still runs in the core: no core runs.
#[test]
fn help_of_a_core_verb_is_answered_from_the_table() {
    let sb = sandbox();
    let out = sb.cli(&["tasks", "--help"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.starts_with("usage: pacer tasks"),
        "{}",
        out.stdout
    );
}

/// The listed verbs are exactly the table's: a verb that no longer exists is not listed.
#[test]
fn help_lists_no_retired_or_hidden_verb() {
    let sb = sandbox();
    let out = sb.cli(&["--help"]);
    for gone in ["orca ", "bench ", "plugin install", "_session", "--pacer-"] {
        assert!(!out.stdout.contains(gone), "help lists {gone:?}");
    }
    assert!(!out.stdout.contains("v2 default"), "stale v2 text");
}

// 2. A usage error is the usage line, last on stderr, exit 2; exactly one line starts `usage:`.
#[test]
fn usage_errors_print_one_usage_line_for_the_verb() {
    let sb = sandbox();
    let cases: &[(&[&str], &str)] = &[
        (&["pause"], "usage: pacer pause <for>"),
        (&["use"], "usage: pacer use <strategy>"),
        (&["strategy", "show"], "usage: pacer strategy show <name>"),
        (
            &["strategy", "show", "a", "b"],
            "usage: pacer strategy show <name>",
        ),
        (&["strategy", "save"], "usage: pacer strategy save <name>"),
        (
            &["strategy", "list", "--bogus"],
            "usage: pacer strategy list",
        ),
        (
            &["strategy", "preview", "--set"],
            "usage: pacer strategy preview",
        ),
        (
            &["project", "strategy", "set", "--repo", "x"],
            "usage: pacer project strategy set",
        ),
        (
            &["project", "strategy", "list", "--bogus"],
            "usage: pacer project strategy list",
        ),
        (&["project"], "usage: pacer project strategy"),
        (&["strategy"], "usage: pacer strategy"),
        (&["api", "call"], "usage: pacer api call"),
        (&["resume", "now"], "usage: pacer resume"),
    ];
    for (args, prefix) in cases {
        let out = sb.cli(args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{args:?}: {}", out.stdout);
        let lines: Vec<&str> = out.stderr.lines().collect();
        assert!(
            lines.last().is_some_and(|l| l.starts_with(prefix)),
            "{args:?}: {lines:?}"
        );
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("usage:")).count(),
            1,
            "{args:?}: {lines:?}"
        );
        assert!(lines.len() <= 2, "{args:?}: {lines:?}");
    }
}

/// `version`, `--version`: one line, `pacer <version>`, exit 0.
#[test]
fn version_prints_one_line() {
    let sb = sandbox();
    let a = sb.cli(&["version"]);
    let b = sb.cli(&["--version"]);
    assert_eq!((a.code, b.code), (0, 0));
    assert_eq!(a.stdout, b.stdout);
    assert!(a.stdout.starts_with("pacer ") && a.stdout.matches('\n').count() == 1);
}

/// The unknown word exits 2 with one line and a pointer, not the whole help.
#[test]
fn an_unknown_command_points_at_help() {
    let sb = sandbox();
    let out = sb.cli(&["frobnicate"]);
    assert_eq!(out.code, 2);
    assert_eq!(
        out.stderr,
        "pacer: unknown command \"frobnicate\"\nRun: pacer help\n"
    );
}

/// Retired verbs say so and exit 2, even though the core still knows them.
#[test]
fn retired_verbs_exit_2_with_their_hint() {
    let sb = sandbox();
    for args in [
        &["orca", "status"][..],
        &["bench"],
        &["plugin", "install"],
        &["plugin", "update"],
        &["plugin", "status", "--json"],
        &["plugin", "uninstall"],
    ] {
        let out = sb.cli(args);
        assert_eq!(out.code, 2, "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(
            out.stderr.contains(" was retired: "),
            "{args:?}: {}",
            out.stderr
        );
        assert_eq!(out.stderr.lines().count(), 1, "{args:?}");
    }
}

// 3. Strategy files: save, use, show, list, remove, with TypeScript's output shapes.
#[test]
fn strategy_verbs_write_and_read_the_strategy_files() {
    let sb = sandbox();
    let saved = sb.cli(&[
        "strategy", "save", "foo", "--from", "default", "--reason", "copy",
    ]);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    let saved: serde_json::Value = serde_json::from_str(&saved.stdout).unwrap();
    assert_eq!(saved["name"], "foo");
    assert!(sb.pacer_home().join("strategies/foo.yaml").is_file());

    let again = sb.cli(&["strategy", "save", "foo", "--reason", "again"]);
    assert_eq!(again.code, 2);
    assert!(
        again.stderr.starts_with("pacer strategy: "),
        "{}",
        again.stderr
    );
    assert!(again.stderr.contains("--overwrite"), "{}", again.stderr);
    assert!(!again.stderr.contains("overwrite:true"));
    let over = sb.cli(&[
        "strategy",
        "save",
        "foo",
        "--reason",
        "again",
        "--overwrite",
    ]);
    assert_eq!(over.code, 0, "{}", over.stderr);

    let used = sb.cli(&["use", "foo"]);
    assert_eq!(used.code, 0, "{}", used.stderr);
    let path = sb.pacer_home().join("strategies/foo.yaml");
    assert_eq!(
        used.stdout,
        format!("active strategy: foo ({})\n", path.display())
    );
    let overwrite_active = sb.cli(&["strategy", "save", "foo", "--reason", "x", "--overwrite"]);
    assert_eq!(overwrite_active.code, 2);
    assert!(
        !overwrite_active.stderr.contains("activeOk"),
        "{}",
        overwrite_active.stderr
    );

    let list: serde_json::Value =
        serde_json::from_str(&sb.cli(&["strategy", "list"]).stdout).unwrap();
    let foo = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "foo")
        .unwrap();
    assert_eq!(foo["active"], true);
    let show = sb.cli(&["strategy", "show", "foo"]);
    assert_eq!(show.code, 0, "{}", show.stderr);

    let busy = sb.cli(&["strategy", "rm", "foo"]);
    assert_eq!(busy.code, 2);
    assert!(
        busy.stderr
            .starts_with("pacer strategy: cannot delete the active strategy")
    );
    let json_use = sb.cli(&["strategy", "use", "default"]);
    assert_eq!(json_use.code, 0, "{}", json_use.stderr);
    let json_use: serde_json::Value = serde_json::from_str(&json_use.stdout).unwrap();
    assert_eq!(json_use["name"], "default");
    assert!(json_use["path"].is_string());
    let removed = sb.cli(&["strategy", "rm", "foo"]);
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    let removed: serde_json::Value = serde_json::from_str(&removed.stdout).unwrap();
    assert_eq!(removed, serde_json::json!({"name": "foo", "deleted": true}));
    assert!(!path.exists());

    let missing = sb.cli(&["strategy", "show", "nope"]);
    assert_eq!(missing.code, 2);
    assert!(
        missing.stderr.starts_with("pacer strategy: "),
        "{}",
        missing.stderr
    );
}

/// `strategy preview` writes nothing; an invalid draft prints the report and exits 2.
#[test]
fn strategy_preview_writes_nothing_and_an_invalid_draft_exits_2() {
    let sb = sandbox();
    let ok = sb.cli(&["strategy", "preview", "--from", "default"]);
    // The ranking comparison needs the usage broker (S1.5): until it lands in process the
    // operation says so and the command exits 2 with the verb's prefix; afterwards it prints JSON.
    if ok.code == 0 {
        assert!(
            serde_json::from_str::<serde_json::Value>(&ok.stdout).is_ok(),
            "{}",
            ok.stdout
        );
    } else {
        assert_eq!(ok.code, 2, "{}", ok.stderr);
        assert!(ok.stderr.starts_with("pacer strategy: "), "{}", ok.stderr);
        assert!(ok.stderr.contains("broker"), "{}", ok.stderr);
    }
    assert!(!sb.pacer_home().join("strategies").exists());
    let bad_set = sb.cli(&["strategy", "preview", "--set", "novalue"]);
    assert_eq!(bad_set.code, 2);
    assert!(
        bad_set.stderr.contains("--set requires k=v"),
        "{}",
        bad_set.stderr
    );
}

/// `strategy build` is still the core's (an agent run): with the core off it is unavailable.
#[test]
fn strategy_build_still_belongs_to_the_core() {
    let sb = sandbox();
    let out = sb.cli(&["strategy", "build"]);
    assert_eq!(out.code, 69, "{}", out.stderr);
}

// 4. Repository policy: set, show, list, remove, and the empty-list refusal.
#[test]
fn project_strategy_verbs_follow_the_revision() {
    let sb = sandbox();
    let repo = sb.repo().to_string_lossy().into_owned();
    let none = sb.cli(&["project", "strategy", "list"]);
    assert_eq!(
        none.stdout,
        "No project overrides; repositories use the global strategy.\n"
    );
    let set = sb.cli(&[
        "project",
        "strategy",
        "set",
        "--repo",
        &repo,
        "--executors",
        "codex",
    ]);
    assert_eq!(set.code, 0, "{}", set.stderr);
    let lines: Vec<&str> = set.stdout.lines().collect();
    assert!(lines[0].ends_with("\u{b7} revision 1"), "{lines:?}");
    assert_eq!(lines[1], "1. codex#codex@local");
    let json = sb.cli(&["project", "--json", "strategy", "show", "--repo", &repo]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    let view: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(view["rev"], 1);
    let empty = sb.cli(&[
        "project",
        "strategy",
        "set",
        "--repo",
        &repo,
        "--executors",
        ",",
    ]);
    assert_eq!(empty.code, 2);
    assert!(
        empty.stderr.contains("needs at least one executor id"),
        "{}",
        empty.stderr
    );
    assert!(
        empty
            .stderr
            .contains("pacer project strategy remove --repo"),
        "{}",
        empty.stderr
    );
    let removed = sb.cli(&["project", "strategy", "remove", "--repo", &repo]);
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    assert!(
        removed.stdout.ends_with("Using global strategy\n"),
        "{}",
        removed.stdout
    );
}
