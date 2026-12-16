//! Generated help (command-line design, "Help text rules") against golden files. Run with
//! `UPDATE_GOLDEN=1` to rewrite them after an intended change to a summary or a usage.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    help::{top_level, usage_line, verb_help},
    router::find,
    table::{Stage, VERBS},
};
use std::path::PathBuf;

fn golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        actual, expected,
        "{name} differs; rerun with UPDATE_GOLDEN=1 if intended"
    );
}

fn row(words: &[&str]) -> &'static pacer_cli::table::Verb {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    find(VERBS, &words).unwrap().0
}

#[test]
fn top_level_help_is_golden() {
    golden("help.txt", &top_level());
}

#[test]
fn one_verb_help_per_native_family_is_golden() {
    golden("help-pause.txt", &verb_help(row(&["pause"])));
    golden("help-api-call.txt", &verb_help(row(&["api", "call"])));
    golden("help-api-list.txt", &verb_help(row(&["api", "list"])));
    golden("help-use.txt", &verb_help(row(&["use"])));
    golden(
        "help-strategy-save.txt",
        &verb_help(row(&["strategy", "save"])),
    );
    golden(
        "help-strategy-preview.txt",
        &verb_help(row(&["strategy", "preview"])),
    );
    golden(
        "help-project-strategy-set.txt",
        &verb_help(row(&["project", "strategy", "set"])),
    );
    golden("help-help.txt", &verb_help(row(&["help"])));
}

#[test]
fn help_lists_every_visible_verb_and_none_that_is_hidden() {
    let help = top_level();
    for verb in VERBS {
        let listed = help.contains(&format!(
            "  {}",
            &pacer_cli::help::usage_body(verb)["pacer ".len()..]
        ));
        let visible = !verb.hidden && !matches!(verb.stage, Stage::Retired(_));
        assert_eq!(listed, visible, "{:?}", verb.path);
    }
}

#[test]
fn generated_usage_is_one_line_starting_usage_pacer() {
    for verb in VERBS {
        let line = usage_line(verb);
        assert!(
            !line.contains('\n')
                || matches!(verb.syntax, pacer_cli::table::Syntax::Text(t) if t.contains('\n')),
            "{:?}",
            verb.path
        );
        assert!(
            line.starts_with(&format!("usage: pacer {}", verb.name())),
            "{line}"
        );
    }
}

/// What the TypeScript CLI printed for `pacer help` (`bun src/cli.ts help`, captured before the
/// core-loop verbs left it; no paths in it).
const TS_HELP: &str = include_str!("../../../test/fixtures/cli-help/ts-help.txt");

/// The command word and the options of each usage entry. An entry starts with two spaces and a
/// word (`usage: pacer` entries count too); deeper-indented lines continue the entry before.
fn entries(help: &str) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
    let mut map: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut current: Option<String> = None;
    for line in help.lines() {
        let text = if line.starts_with("  ") && !line.starts_with("   ") {
            let body = line.trim();
            let body = body.strip_prefix("usage: pacer ").unwrap_or(body);
            current = body.split_whitespace().next().map(str::to_owned);
            body
        } else if line.starts_with("   ") && current.is_some() {
            line.trim()
        } else {
            current = None;
            continue;
        };
        let Some(command) = &current else { continue };
        let options = map.entry(command.clone()).or_default();
        for word in text.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
            let flag = word.starts_with("--") && word.len() > 2;
            if flag || (word.starts_with('-') && word.len() == 2) {
                options.insert(word.to_owned());
            }
        }
    }
    map
}

/// Commands and options the TypeScript usage listed that the Rust help does not, each with the
/// reason. `None` excuses a whole command that the help no longer lists; `Some(option)` excuses
/// that one option of a command that is still listed. Anything else missing is a regression of
/// the help (`docs/testing/s1-divergences.md`, "Help and usage").
const NOT_LISTED: &[(&str, Option<&str>, &str)] = &[
    (
        "--version",
        None,
        "hidden alias of `version` (the table row is hidden)",
    ),
    (
        "bench",
        None,
        "retired (command-line design, A7); the table row prints the retirement",
    ),
    (
        "orca",
        None,
        "retired (command-line design, A2); the table row prints the retirement",
    ),
    (
        "serve",
        Some("--internal"),
        "`--internal` is the core's own supervised-child flag, not a user form",
    ),
    (
        "account",
        Some("--allow-paid"),
        "`account set --allow-paid` became `account edit` in S2",
    ),
    (
        "_activity",
        None,
        "hidden maintenance worker (the TypeScript usage marks it internal)",
    ),
];

#[test]
fn every_command_and_option_the_typescript_usage_listed_is_in_the_help() {
    let rust = entries(&top_level());
    let ts = entries(TS_HELP);
    assert!(ts.len() > 40, "fixture parsed to {} commands", ts.len());
    let mut missing = Vec::new();
    for (command, options) in &ts {
        let command_excused = NOT_LISTED
            .iter()
            .any(|(c, option, _)| c == command && option.is_none());
        let Some(listed) = rust.get(command) else {
            if !command_excused {
                missing.push(format!("command {command}"));
            }
            continue;
        };
        for option in options {
            let excused = NOT_LISTED
                .iter()
                .any(|(c, o, _)| c == command && o.is_none_or(|o| o == option));
            if !listed.contains(option) && !excused {
                missing.push(format!("{command} {option}"));
            }
        }
    }
    assert!(missing.is_empty(), "the help dropped: {missing:?}");
    // Every excuse still describes something the TypeScript usage had, and something the Rust
    // help really lacks (a stale option excuse would hide a later regression).
    for (command, option, _) in NOT_LISTED {
        let options = ts.get(*command);
        assert!(options.is_some(), "stale excuse for {command}");
        match (option, rust.get(*command)) {
            (Some(option), Some(listed)) => {
                assert!(
                    options.unwrap().contains(*option),
                    "stale excuse {command} {option}"
                );
                assert!(
                    !listed.contains(*option),
                    "{command} {option} is listed now: drop the excuse"
                );
            }
            (Some(option), None) => {
                panic!("{command} {option}: the command is gone, excuse the command")
            }
            (None, _) => {}
        }
    }
}

/// `pacer dispatch --help` is the TypeScript usage error (exit 2, the usage line on stderr),
/// not a help page: the command parsed its own words, and `--help` was one of them. The other
/// verbs print their help and exit 0 (`s1-divergences.md`, "Help and usage").
#[test]
fn dispatch_keeps_the_typescript_usage_error_for_help() {
    use pacer_cli::{env::CliEnv, router::route};
    let env = CliEnv::from_vars(std::collections::HashMap::new());
    for flag in ["--help", "-h"] {
        let row = row(&["dispatch"]);
        assert!(row.raw_args, "dispatch parses its own words");
        let args = vec!["dispatch".to_owned(), flag.to_owned()];
        // Usage errors exit 2 and print nothing on stdout (the router prints on stderr).
        assert_eq!(
            route(VERBS, &args, &env),
            pacer_cli::router::Outcome::Done(2),
            "dispatch {flag}"
        );
    }
}
