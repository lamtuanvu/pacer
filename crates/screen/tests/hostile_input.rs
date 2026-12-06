//! Hostile or malformed terminal output must neither panic nor run away.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use pacer_screen::Screen;

fn within(limit: Duration, run: impl FnOnce()) {
    let started = Instant::now();
    run();
    assert!(started.elapsed() < limit, "took {:?}", started.elapsed());
}

#[test]
fn reverse_index_above_the_scroll_margin_stays_on_the_first_row() {
    for input in [&b"\x1b[5;20r\x1bM"[..], b"\x1b[2;10r\x1b[H\x1bM"] {
        let mut screen = Screen::new(80, 24);
        screen.write(input);
        assert_eq!(screen.buffer().y, 0);
        assert!(!screen.replay().is_empty());
    }
}

#[test]
fn huge_csi_counts_return_quickly_and_match_the_capped_grid() {
    for final_byte in ["L", "M", "S", "T", "I", "Z"] {
        let mut huge = Screen::new(80, 24);
        let mut capped = Screen::new(80, 24);
        let setup = b"\x1b[3;10rtext\r\nmore\r\nlines\x1b[2;1H";
        huge.write(setup);
        capped.write(setup);
        within(Duration::from_secs(2), || {
            huge.write(format!("\x1b[2147483647{final_byte}").as_bytes());
        });
        capped.write(format!("\x1b[24{final_byte}").as_bytes());
        assert_eq!(huge.replay(), capped.replay(), "CSI n {final_byte}");
    }
}

#[test]
fn huge_repeat_count_is_bounded() {
    let mut screen = Screen::new(80, 24);
    within(Duration::from_secs(5), || {
        screen.write(b"A\x1b[2147483647b");
    });
    assert!(screen.plain(true).contains("AAAAAAAA"));
}

#[test]
fn unterminated_osc_does_not_grow_without_bound() {
    let mut screen = Screen::new(80, 24);
    screen.write(b"\x1b]0;");
    let chunk = vec![b'a'; 1_000_000];
    for _ in 0..12 {
        screen.write(&chunk);
    }
    screen.write(b"\x07ok");
    assert!(screen.plain(true).contains("ok"));
}

#[test]
fn resize_and_scrollback_are_clamped() {
    let mut screen = Screen::with_scrollback(2, 1, usize::MAX);
    screen.resize(usize::MAX, usize::MAX);
    assert!(screen.cols() <= pacer_screen::MAX_COLS);
    assert!(screen.rows() <= pacer_screen::MAX_ROWS);
    screen.resize(0, 0);
    assert!(screen.cols() >= 2 && screen.rows() >= 1);
    screen.write(b"x\r\ny");
    assert!(!screen.replay().is_empty());
}

#[test]
fn capped_repeat_of_a_wide_character_matches_the_full_repeat() {
    // 5 columns hold two wide characters per row, so the wrap period is 2, not 5.
    for count in [25usize, 26, 27, 61] {
        let mut capped = Screen::with_scrollback(5, 3, 1);
        capped.write(format!("{}\x1b[{count}b", "\u{1100}").as_bytes());
        let mut full = Screen::with_scrollback(5, 3, 1);
        full.write("\u{1100}".repeat(count + 1).as_bytes());
        assert_eq!(capped.replay(), full.replay(), "count {count}");
    }
}
