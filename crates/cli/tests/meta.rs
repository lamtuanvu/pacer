//! C7: path matching for three-word verbs, the usage-error shape of every table-parsed row, and
//! the retired set.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    args::{Parse, parse},
    help::usage_line,
    router::find,
    table::{Stage, Syntax, VERBS},
};

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

#[test]
fn three_word_paths_match_longest_first_and_flags_may_come_before() {
    let cases: &[(&[&str], &[&str], &[&str])] = &[
        (
            &["project", "strategy", "list"],
            &["project", "strategy", "list"],
            &[],
        ),
        (
            &["project", "--json", "strategy", "show", "--repo", "x"],
            &["project", "strategy", "show"],
            &["--json", "--repo", "x"],
        ),
        (&["project", "strategy"], &["project", "strategy"], &[]),
        (
            &["project", "strategy", "frob"],
            &["project", "strategy"],
            &["frob"],
        ),
        (&["project"], &["project"], &[]),
        (
            &["strategy", "build", "--agent", "a"],
            &["strategy", "build"],
            &["--agent", "a"],
        ),
        (&["strategy", "rm", "x"], &["strategy", "rm"], &["x"]),
    ];
    for (words, path, rest) in cases {
        let (row, after) = find(VERBS, &argv(words)).unwrap();
        assert_eq!(row.path, *path, "{words:?}");
        assert_eq!(after, argv(rest), "{words:?}");
    }
}

/// Every row the table parses answers an unknown flag with a usage error whose usage line is one
/// line that starts `usage: pacer <verb path>`.
#[test]
fn every_parsed_row_rejects_an_unknown_flag_with_a_one_line_usage() {
    let mut checked = 0;
    for verb in VERBS {
        if verb.run.is_none() || !matches!(verb.syntax, Syntax::Table) {
            continue;
        }
        let Parse::Usage(error) = parse(verb, &argv(&["--no-such-flag"])) else {
            panic!("{:?} accepted an unknown flag", verb.path);
        };
        assert!(!error.problem.contains('\n'), "{:?}", verb.path);
        let line = usage_line(verb);
        assert!(!line.contains('\n'), "{:?}", verb.path);
        assert!(
            line.starts_with(&format!("usage: pacer {}", verb.name())),
            "{line}"
        );
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} rows were checked");
}

/// A retired row is never listed, never has a handler and always carries a hint.
#[test]
fn retired_rows_have_a_hint_and_no_handler() {
    let retired: Vec<&str> = VERBS
        .iter()
        .filter(|v| matches!(v.stage, Stage::Retired(_)))
        .map(|v| v.path[0])
        .collect();
    assert!(retired.contains(&"orca") && retired.contains(&"bench") && retired.contains(&"plugin"));
    for verb in VERBS {
        if let Stage::Retired(hint) = verb.stage {
            assert!(verb.run.is_none(), "{:?}", verb.path);
            assert!(hint.len() > 20, "{:?}: {hint}", verb.path);
        }
    }
}

/// A native row that is table-parsed must say where its work goes: an operation, or local.
#[test]
fn native_parsed_rows_declare_their_operation() {
    for verb in VERBS {
        if verb.run.is_some() && matches!(verb.syntax, Syntax::Table) {
            assert!(
                !matches!(verb.op, pacer_cli::table::Op::None)
                    || verb.path == ["api", "call"]
                    || verb.hidden,
                "{:?} declares no operation",
                verb.path
            );
        }
    }
}
