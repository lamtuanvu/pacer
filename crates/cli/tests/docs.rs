//! `docs/cli.md` carries the verb list generated from the command table (command-line design,
//! "Help text rules" 8). Run with `UPDATE_GOLDEN=1` to rewrite it after an intended change.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    help::{DOCS_BEGIN, DOCS_END, docs_verb_list},
    table::VERBS,
};
use std::{collections::BTreeSet, path::PathBuf};

fn doc_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/cli.md")
}

fn split(doc: &str) -> (usize, usize) {
    let begin = doc.find(DOCS_BEGIN).unwrap();
    let end = doc.find(DOCS_END).unwrap();
    assert!(begin < end, "markers out of order");
    (begin + DOCS_BEGIN.len(), end)
}

#[test]
fn the_verb_list_in_the_docs_equals_the_table() {
    let path = doc_path();
    let doc = std::fs::read_to_string(&path).unwrap();
    let (from, to) = split(&doc);
    let expected = format!("\n{}", docs_verb_list());
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        let rewritten = format!("{}{expected}{}", &doc[..from], &doc[to..]);
        std::fs::write(&path, rewritten).unwrap();
        return;
    }
    assert_eq!(
        &doc[from..to],
        expected,
        "docs/cli.md verb list differs from the table; rerun with UPDATE_GOLDEN=1"
    );
}

/// Prose that tells a reader to run `pacer <word>` must name a verb the table knows (listed,
/// hidden or retired), so a verb removed from the table cannot linger in the guide.
#[test]
fn every_command_the_guide_tells_a_reader_to_run_is_in_the_table() {
    let doc = std::fs::read_to_string(doc_path()).unwrap();
    // Commands the guide names only to say they are gone ("Console retirement").
    const REMOVED: [&str; 1] = ["console"];
    let known: BTreeSet<&str> = VERBS.iter().map(|v| v.path[0]).chain(REMOVED).collect();
    let mut unknown = BTreeSet::new();
    let mut in_fence = false;
    for line in doc.lines() {
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("pacer ") {
            let before = rest[..at].chars().last();
            let after = &rest[at + "pacer ".len()..];
            rest = after;
            // Only a command position: line start in a code block, or inside backticks.
            let command_position = (in_fence && at == 0) || before == Some('`');
            if !command_position {
                continue;
            }
            let word: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            if word.is_empty() || word.starts_with('-') && word.len() == 1 {
                continue;
            }
            if !known.contains(word.as_str()) {
                unknown.insert(word);
            }
        }
    }
    assert!(
        unknown.is_empty(),
        "docs/cli.md names unknown commands: {unknown:?}"
    );
}
