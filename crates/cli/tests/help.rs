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
