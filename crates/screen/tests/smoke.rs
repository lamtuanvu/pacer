//! Integration tests for the pacer-screen `Screen` facade (B5-2, ADR 0031).
//!
//! These exercise the stable public surface: `new`/`output`/`resize`,
//! `plain` (both viewport and cursor-through modes), the checkpoint ANSI
//! export through `checkpoint()` + `restore()` on a fresh screen, and the
//! embedded Unicode width table. Full replay-gate parity with the TS oracle
//! is exercised by `scripts/replay-gate` (run.ts, driven by the
//! `replay_candidate` example) and the bun gate tests.

use pacer_screen::{Screen, DEFAULT_SCROLLBACK};

#[test]
fn width_default_is_single() {
    // A normal scalar draws on one cell; combining ranges are 0.
    assert_eq!(pacer_screen::width::width('a' as u32), 1);
    assert_eq!(pacer_screen::width::width('汉' as u32), 2);
    assert_eq!(pacer_screen::width::width(0x0300), 0); // combining acute
}

#[test]
fn default_scrollback_is_xterm() {
    assert_eq!(DEFAULT_SCROLLBACK, 5000);
}

#[test]
fn output_prints_and_plain_reads_back() {
    let mut s = Screen::new(80, 24);
    let replies = s.output(b"hello");
    assert!(replies.is_empty());
    assert_eq!(s.plain(false), "hello");
}

#[test]
fn plain_cursor_vs_viewport() {
    let mut s = Screen::new(80, 24);
    // One line of content: cursor mode is exactly the content.
    s.output(b"line");
    assert_eq!(s.plain(false), "line");
    // Through-viewport mode spans the full visible page (blank rows follow).
    assert!(s.plain(true).starts_with("line"));
    // A multi-line write lands below the fold on a tall screen (not covered
    // here); cursor-through mode joins wrapped lines with "\n".
    s.output(b"\r\nmore");
    assert_eq!(s.plain(false), "line\nmore");
}

#[test]
fn checkpoint_restore_roundtrips_state() {
    let mut s = Screen::new(80, 24);
    s.output(b"\x1b[31mred\x1b[0m \x1b[32mgreen\x1b[0m\x1b[2;3H\x1b[?25l");
    let cp = s.checkpoint();

    // Restore into a fresh screen reproduces the gate state byte-for-byte.
    let mut r = Screen::new(cp.cols, cp.rows);
    r.restore(cp.cols, cp.rows, cp.screen_ansi.as_bytes());
    assert_eq!(r.gate_state(), s.gate_state());
}

#[test]
fn gate_state_reports_modes_and_rows() {
    let mut s = Screen::new(80, 24);
    s.output(b"\x1b[?1049h"); // alternate screen
    s.output(b"\x1b[?25l\x1b[?1h"); // hide cursor, app cursor keys
    let st = s.gate_state();
    assert_eq!(st["type"], "alternate");
    assert_eq!(st["cursorVisible"], serde_json::json!(false));
    assert_eq!(st["modes"]["applicationCursorKeysMode"], serde_json::json!(true));
}

#[test]
fn query_replies_are_surfaces() {
    let mut s = Screen::new(80, 24);
    let replies = s.output(b"\x1b[5n"); // DSR: device status
    assert!(!replies.is_empty());
    assert!(!replies[0].cursor_report);
}

#[test]
fn resize_keeps_screen_callable() {
    let mut s = Screen::new(80, 24);
    s.output(b"text");
    s.resize(100, 30);
    assert_eq!(s.cols(), 100);
    assert_eq!(s.rows(), 30);
    let _ = s.gate_state();
}