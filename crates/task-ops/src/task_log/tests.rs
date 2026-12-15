#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::fs;

#[test]
fn exit_receipt_number_matches_js_number_and_trim() {
    for whitespace in [
        '\u{0009}', '\u{000A}', '\u{000B}', '\u{000C}', '\u{000D}', '\u{0020}', '\u{00A0}',
        '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}',
        '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200A}', '\u{2028}', '\u{2029}',
        '\u{202F}', '\u{205F}', '\u{3000}', '\u{FEFF}',
    ] {
        assert_eq!(js_trim(&format!("{whitespace}2{whitespace}")), "2");
    }
    for non_js_whitespace in ['\u{0085}', '\u{180E}'] {
        assert!(!finite_js_number(&format!("{non_js_whitespace}2")));
    }
    for (text, expected) in [
        ("0", true),
        ("0x10", true),
        ("0b101", true),
        ("0o77", true),
        ("0x", false),
        ("0xg", false),
        ("Infinity", false),
        ("\u{feff}0x10\u{feff}", true),
        ("\u{2028}0b101\u{2029}", true),
        ("\u{00a0}2\u{3000}", true),
        ("\u{0085}2", false),
    ] {
        assert_eq!(finite_js_number(text), expected, "{text:?}");
    }
    assert!(!finite_js_number(&format!("0x{}", "f".repeat(400))));
    assert!(finite_js_number(&format!("0x1{}", "0".repeat(255))));
}

fn journal_line(seq: u64, msg: Value) -> String {
    format!(
        "{}\n",
        json!({"seq": seq, "dir": "out", "at": 0, "msg": msg})
    )
}

fn text(text: &str) -> Value {
    json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
}

fn native_task(dir: &Path) -> Value {
    json!({"state":"running","run":{"dir":dir},"attempts":[]})
}

#[test]
fn a_native_run_renders_the_journal_and_counts_journal_bytes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("launch.json"), r#"{"driver":"claude"}"#).unwrap();
    let first = journal_line(1, text("one"));
    let second = journal_line(2, text("two"));
    let torn = &journal_line(3, text("three"))[..20];
    fs::write(
        dir.path().join("protocol.jsonl"),
        format!("{first}{second}{torn}"),
    )
    .unwrap();
    fs::write(dir.path().join("stdout"), "legacy text").unwrap();
    let task = native_task(dir.path());
    let page = read_page(&task, 0, 0).unwrap();
    assert_eq!(page.stdout, "one\ntwo\n");
    assert_eq!(page.next_stdout, (first.len() + second.len()) as u64);
    assert!(!page.done);
    let again = read_page(&task, page.next_stdout, 0).unwrap();
    assert_eq!(
        (again.stdout.as_str(), again.next_stdout),
        ("", page.next_stdout)
    );
    let mut journal = fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("protocol.jsonl"))
        .unwrap();
    use std::io::Write;
    journal.write_all(b"\n").unwrap();
    let healed = read_page(&task, page.next_stdout, 0).unwrap();
    assert_eq!(healed.stdout, "", "a damaged line is skipped");
    assert!(healed.next_stdout > page.next_stdout);
}

#[test]
fn a_run_without_a_journal_reads_the_legacy_stdout() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("stdout"), "legacy text").unwrap();
    fs::write(dir.path().join("stderr"), "warn").unwrap();
    let page = read_page(&native_task(dir.path()), 0, 0).unwrap();
    assert_eq!(
        (page.stdout.as_str(), page.next_stdout),
        ("legacy text", 11)
    );
    assert_eq!((page.stderr.as_str(), page.next_stderr), ("warn", 4));
    let native = {
        fs::write(dir.path().join("launch.json"), "{}").unwrap();
        read_page(&native_task(dir.path()), 0, 0).unwrap()
    };
    assert_ne!(
        native.source, page.source,
        "the source names the journal once it is native"
    );
}

#[test]
fn a_line_longer_than_a_page_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let big = journal_line(1, text(&"x".repeat(PAGE as usize)));
    let after = journal_line(2, text("after"));
    fs::write(dir.path().join("launch.json"), r#"{"driver":"claude"}"#).unwrap();
    fs::write(dir.path().join("protocol.jsonl"), format!("{big}{after}")).unwrap();
    let task = native_task(dir.path());
    let (mut offset, mut out) = (0, String::new());
    for _ in 0..4 {
        let page = read_page(&task, offset, 0).unwrap();
        out.push_str(&page.stdout);
        offset = page.next_stdout;
    }
    assert_eq!(
        out,
        format!("[skipped {PAGE} bytes of a line longer than a page]\nafter\n")
    );
    assert_eq!(offset, (big.len() + after.len()) as u64);
}

/// Runs `expr` over every value in bun (the TypeScript runtime) and returns its verdicts.
fn bun_accepts(values: &[&str], expr: &str) -> Vec<bool> {
    let input = serde_json::to_string(values).unwrap();
    let code = format!("console.log(JSON.stringify({input}.map(s => {expr})))");
    let output = std::process::Command::new("bun")
        .args(["-e", &code])
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn the_exit_receipt_is_accepted_as_javascript_accepts_it() {
    const VALUES: &[&str] = &[
        "0",
        " 1.0 ",
        "1e2",
        "0x10",
        "0b11",
        "0o7",
        "",
        " ",
        "NaN",
        "Infinity",
        "1e999",
        "0x",
        "+0x10",
        "1_0",
        "\u{feff} 2 \u{feff}",
        "\u{0085}2",
    ];
    const TRIMMED: &[&str] = &[
        "\u{0085} 2",
        "\u{feff} 2",
        "\u{2028}2\u{2029}",
        "\u{00a0}2",
        "\u{1680}2",
        "\u{2000}2",
        "\u{2001}2",
        "\u{2002}2",
        "\u{2003}2",
        "\u{2004}2",
        "\u{2005}2",
        "\u{2006}2",
        "\u{2007}2",
        "\u{2008}2",
        "\u{2009}2",
        "\u{200a}2",
        "\u{202f}2",
        "\u{205f}2",
        "\u{3000}2",
        "\t2\n",
    ];
    let dir = tempfile::tempdir().unwrap();
    let task = json!({"state":"running","run":{"dir":dir.path()},"attempts":[]});
    for (values, expr) in [
        (VALUES, "s.trim() !== '' && Number.isFinite(Number(s))"),
        (
            TRIMMED,
            "{ const t=s.trim(); return t!=='' && Number.isFinite(Number(t)); }",
        ),
    ] {
        for (value, expected) in values.iter().zip(bun_accepts(values, expr)) {
            fs::write(dir.path().join("exit"), value).unwrap();
            assert_eq!(read_page(&task, 0, 0).unwrap().done, expected, "{value:?}");
        }
    }
}

fn delta_line(seq: u64) -> String {
    journal_line(
        seq,
        json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}}}),
    )
}

fn pages(task: &Value) -> Vec<Page> {
    let mut offset = 0;
    let mut out = Vec::new();
    loop {
        let page = read_page(task, offset, 0).unwrap();
        if page.next_stdout == offset {
            return out;
        }
        offset = page.next_stdout;
        out.push(page);
    }
}

#[test]
fn a_page_that_renders_to_nothing_still_advances_and_the_text_after_it_is_read() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("launch.json"), r#"{"driver":"claude"}"#).unwrap();
    let mut journal = String::new();
    let mut seq = 0;
    while journal.len() < PAGE as usize + 4096 {
        seq += 1;
        journal.push_str(&delta_line(seq));
    }
    let text_at = journal.len();
    journal.push_str(&journal_line(seq + 1, text("after the deltas")));
    fs::write(dir.path().join("protocol.jsonl"), &journal).unwrap();
    let task = json!({"state":"done","run":{"dir":dir.path()},"attempts":[]});
    let first = read_page(&task, 0, 0).unwrap();
    assert_eq!(first.stdout, "");
    assert!(first.next_stdout > 0 && first.done);
    let all = pages(&task);
    assert_eq!(
        all.iter().map(|p| p.stdout.as_str()).collect::<String>(),
        "after the deltas\n"
    );
    assert_eq!(all.last().unwrap().next_stdout, journal.len() as u64);
    assert!(text_at > PAGE as usize);
}

#[test]
fn many_lines_across_page_boundaries_are_neither_dropped_nor_repeated() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("launch.json"), r#"{"driver":"claude"}"#).unwrap();
    let count = 6_000;
    let journal: String = (1..=count)
        .map(|n| journal_line(n, text(&format!("line {n} {}", "p".repeat(60)))))
        .collect();
    assert!(journal.len() > 2 * PAGE as usize);
    fs::write(dir.path().join("protocol.jsonl"), &journal).unwrap();
    let task = json!({"state":"running","run":{"dir":dir.path()},"attempts":[]});
    let all = pages(&task);
    assert!(all.len() >= 3);
    let joined: String = all.iter().map(|p| p.stdout.as_str()).collect();
    let expected: String = (1..=count)
        .map(|n| format!("line {n} {}\n", "p".repeat(60)))
        .collect();
    assert_eq!(joined, expected);
    assert_eq!(all.last().unwrap().next_stdout, journal.len() as u64);
    let mut at = 0;
    for page in &all {
        assert!(page.next_stdout - at <= PAGE);
        at = page.next_stdout;
    }
}
