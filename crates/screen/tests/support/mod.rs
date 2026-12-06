//! Shared by the replay gate driver (an example) and the fixture tests: the gate's state document and the
//! chunk/resize schedule of a corpus stream.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use pacer_screen::{
    BG_DIM, BG_ITALIC, BG_OVERLINE, Cell, FG_BLINK, FG_BOLD, FG_INVERSE, FG_INVISIBLE,
    FG_STRIKETHROUGH, MouseTracking, Screen,
};
use serde_json::{Value, json};

pub fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn unb64(text: &str) -> Vec<u8> {
    STANDARD.decode(text).unwrap_or_default()
}

fn flags(cell: &Cell) -> u32 {
    let a = &cell.attr;
    u32::from(a.fg & FG_BOLD != 0)
        | u32::from(a.bg & BG_ITALIC != 0) << 1
        | u32::from(a.bg & BG_DIM != 0) << 2
        | u32::from(a.is_underline()) << 3
        | u32::from(a.fg & FG_BLINK != 0) << 4
        | u32::from(a.fg & FG_INVERSE != 0) << 5
        | u32::from(a.fg & FG_INVISIBLE != 0) << 6
        | u32::from(a.fg & FG_STRIKETHROUGH != 0) << 7
        | u32::from(a.bg & BG_OVERLINE != 0) << 8
}

pub fn state(screen: &Screen) -> Value {
    let buffer = screen.buffer();
    let mut rows = Vec::new();
    for line in &buffer.lines {
        let mut runs: Vec<(u64, Value, [i64; 7])> = Vec::new();
        for cell in &line.cells {
            let key = [
                i64::from(cell.width),
                i64::from(cell.attr.fg_mode()),
                cell.attr.fg_color(),
                i64::from(cell.attr.bg_mode()),
                cell.attr.bg_color(),
                i64::from(flags(cell)),
                0,
            ];
            let chars = Value::String(cell.chars());
            match runs.last_mut() {
                Some(last) if last.1 == chars && last.2 == key => last.0 += 1,
                _ => runs.push((1, chars, key)),
            }
        }
        let runs: Vec<Value> = runs
            .into_iter()
            .map(|(count, chars, k)| json!([count, chars, k[0], k[1], k[2], k[3], k[4], k[5]]))
            .collect();
        rows.push(json!([line.wrapped, runs]));
    }
    let modes = screen.modes();
    let mouse = match modes.mouse_tracking {
        MouseTracking::None => "none",
        MouseTracking::X10 => "x10",
        MouseTracking::Vt200 => "vt200",
        MouseTracking::Drag => "drag",
        MouseTracking::Any => "any",
    };
    json!({
        "cols": screen.cols(), "rows": screen.rows(), "cursorVisible": screen.cursor_visible(),
        "type": if screen.is_alternate() { "alternate" } else { "normal" },
        "cursorX": buffer.x, "cursorY": buffer.y, "baseY": buffer.ybase, "viewportY": buffer.ydisp,
        "scrollTop": buffer.scroll_top, "scrollBottom": buffer.scroll_bottom,
        "modes": {
            "applicationCursorKeysMode": modes.application_cursor_keys,
            "applicationKeypadMode": modes.application_keypad,
            "bracketedPasteMode": modes.bracketed_paste,
            "insertMode": modes.insert,
            "mouseTrackingMode": mouse,
            "originMode": modes.origin,
            "reverseWraparoundMode": modes.reverse_wraparound,
            "sendFocusMode": modes.send_focus,
            "synchronizedOutputMode": modes.synchronized_output,
            "wraparoundMode": modes.wraparound,
        },
        "buffer": rows,
    })
}

pub fn restore(cols: usize, rows: usize, replay: &[u8], continuation: Option<&[u8]>) -> Value {
    let mut screen = Screen::with_scrollback(cols, rows, 5000);
    screen.write(replay);
    if let Some(bytes) = continuation {
        screen.write(bytes);
    }
    state(&screen)
}

/// One corpus stream.
pub struct Stream {
    pub cols: usize,
    pub rows: usize,
    pub data: Vec<u8>,
    pub chunk_sizes: Vec<usize>,
    pub resizes: Vec<(usize, usize, usize)>,
}

/// Feed `stream` in its chunk schedule with its resizes. Returns the screen and every reply, oldest first.
pub fn run(stream: &Stream) -> (Screen, Vec<String>) {
    let sizes = if stream.chunk_sizes.is_empty() {
        vec![stream.data.len().max(1)]
    } else {
        stream.chunk_sizes.clone()
    };
    let mut resizes = stream.resizes.clone();
    resizes.sort_by_key(|resize| resize.0);
    let mut screen = Screen::with_scrollback(stream.cols, stream.rows, 5000);
    let mut replies = Vec::new();
    let mut offset = 0usize;
    let mut index = 0usize;
    let mut emit = |screen: &mut Screen, end: usize, offset: &mut usize| {
        while *offset < end {
            let size = sizes[index % sizes.len()];
            index += 1;
            let next = end.min(*offset + size);
            screen.write(&stream.data[*offset..next]);
            replies.extend(screen.take_replies());
            *offset = next;
        }
    };
    for (at, cols, rows) in resizes {
        emit(&mut screen, at.min(stream.data.len()), &mut offset);
        screen.resize(cols, rows);
    }
    emit(&mut screen, stream.data.len(), &mut offset);
    (screen, replies)
}
