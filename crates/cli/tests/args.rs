//! Parser rules (command-line design, "Parsing rules") on a synthetic row.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    args::{Parse, parse},
    roles::RoleSet,
    table::{Arg, Flag, Group, Kind, Verb},
};

static VERB: Verb = Verb::new(&["demo"], Group::Meta, "a demo", RoleSet::PERSON)
    .args(&[
        Arg::required("id", ""),
        Arg {
            name: "more",
            kind: Kind::Str,
            required: false,
            variadic: true,
            help: "",
        },
    ])
    .flags(&[
        Flag::boolean("json", ""),
        Flag::valued("note", "<text>", ""),
        Flag {
            name: "n",
            kind: Kind::Int { min: 1, max: 3000 },
            repeatable: false,
            required: false,
            value: "<n>",
            help: "",
        },
        Flag {
            name: "mode",
            kind: Kind::Enum(&["a", "b"]),
            repeatable: false,
            required: false,
            value: "<m>",
            help: "",
        },
        Flag {
            name: "tag",
            kind: Kind::Str,
            repeatable: true,
            required: false,
            value: "<t>",
            help: "",
        },
        Flag {
            name: "must",
            kind: Kind::Str,
            repeatable: false,
            required: true,
            value: "<t>",
            help: "",
        },
    ]);

fn p(words: &[&str]) -> Parse {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    parse(&VERB, &words)
}

fn ok(words: &[&str]) -> pacer_cli::args::Parsed {
    match p(words) {
        Parse::Ok(parsed) => parsed,
        other => panic!("{words:?}: {other:?}"),
    }
}

fn problem(words: &[&str]) -> String {
    match p(words) {
        Parse::Usage(error) => error.problem,
        other => panic!("{words:?}: {other:?}"),
    }
}

#[test]
fn flag_values_take_both_forms() {
    assert_eq!(
        ok(&["x", "--must", "m", "--note", "hi"]).flag("note"),
        Some("hi")
    );
    assert_eq!(ok(&["x", "--must=m", "--note=hi"]).flag("note"), Some("hi"));
}

#[test]
fn a_boolean_flag_never_takes_a_value_even_before_a_positional() {
    let parsed = ok(&["--json", "x", "--must", "m"]);
    assert!(parsed.has("json"));
    assert_eq!(parsed.positionals, ["x"]);
    assert!(problem(&["x", "--must", "m", "--json=1"]).contains("takes no value"));
}

#[test]
fn a_valued_flag_as_the_last_word_is_an_error_not_a_boolean() {
    assert!(problem(&["x", "--must", "m", "--note"]).contains("needs a value"));
    // A value may not start with `--` unless written with `=`.
    assert!(problem(&["x", "--must", "m", "--note", "--json"]).contains("needs a value"));
    assert_eq!(
        ok(&["x", "--must=m", "--note=--json"]).flag("note"),
        Some("--json")
    );
}

#[test]
fn double_dash_ends_flags_and_a_lone_dash_is_a_positional() {
    let parsed = ok(&["x", "--must", "m", "--", "--json", "-"]);
    assert_eq!(parsed.positionals, ["x", "--json", "-"]);
    assert!(!parsed.has("json"));
}

#[test]
fn unknown_repeated_and_missing_are_usage_errors() {
    assert!(problem(&["x", "--must", "m", "--nope"]).contains("unknown flag --nope"));
    assert!(problem(&["x", "--must", "m", "-z"]).contains("unknown flag -z"));
    assert!(
        problem(&["x", "--must", "m", "--note", "a", "--note", "b"]).contains("more than once")
    );
    assert_eq!(
        ok(&["x", "--must", "m", "--tag", "a", "--tag", "b"]).all("tag"),
        ["a", "b"]
    );
    assert!(problem(&["--must", "m"]).contains("missing <id>"));
    assert!(problem(&["x"]).contains("missing --must"));
}

#[test]
fn values_are_range_and_enum_checked() {
    assert_eq!(
        ok(&["x", "--must", "m", "--n", "3000"]).flag("n"),
        Some("3000")
    );
    assert_eq!(
        problem(&["x", "--must", "m", "--n", "3001"]),
        "n must be 1 to 3000"
    );
    assert_eq!(
        problem(&["x", "--must", "m", "--n", "0"]),
        "n must be 1 to 3000"
    );
    assert!(problem(&["x", "--must", "m", "--n", "1e3"]).contains("1 to 3000"));
    assert!(problem(&["x", "--must", "m", "--n", "+5"]).contains("1 to 3000"));
    assert!(problem(&["x", "--must", "m", "--mode", "c"]).contains("a|b"));
}

#[test]
fn variadic_positionals_collect_and_extra_positionals_are_refused() {
    assert_eq!(
        ok(&["x", "y", "z", "--must", "m"]).positionals,
        ["x", "y", "z"]
    );
    static ONE: Verb =
        Verb::new(&["one"], Group::Meta, "s", RoleSet::PERSON).args(&[Arg::required("a", "")]);
    let words = vec!["a".to_owned(), "b".to_owned()];
    assert!(
        matches!(parse(&ONE, &words), Parse::Usage(e) if e.bare && e.problem.contains("unexpected argument b"))
    );
}

#[test]
fn help_is_recognised_before_double_dash_only() {
    assert_eq!(p(&["x", "-h"]), Parse::Help);
    assert_eq!(p(&["--help"]), Parse::Help);
    assert_eq!(
        ok(&["x", "--must", "m", "--", "-h"]).positionals,
        ["x", "-h"]
    );
}

/// The parser never panics, whatever it is given.
#[test]
fn random_argv_never_panics() {
    let pool = [
        "--json", "--note", "--note=", "--n", "5", "-", "--", "-h", "--must", "x", "--tag", "=",
        "--=", "---", "-z", "",
    ];
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    for _ in 0..4000 {
        let mut words = Vec::new();
        for _ in 0..(state % 7) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            words.push(pool[(state % pool.len() as u64) as usize].to_owned());
        }
        let _ = parse(&VERB, &words);
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
    }
}
