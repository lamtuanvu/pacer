//! The screen model: xterm.js 6.0.0 `InputHandler`, `BufferService` and `CoreService` semantics (MIT)
//! on top of `Buffer`.
use crate::buffer::Buffer;
use crate::cell::*;
use crate::parser::{Handler, Params, Parser, Utf8Decoder};
use crate::width::Props;

/// The character sets xterm.js switches between. `None` is US ASCII (the default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    /// DEC special graphics (`ESC ( 0`).
    Dec,
    /// UK (`ESC ( A`).
    Uk,
}

impl Charset {
    fn map(self, code: u32) -> u32 {
        match self {
            Charset::Uk => {
                if code == 0x23 {
                    0xA3
                } else {
                    code
                }
            }
            Charset::Dec => match char::from_u32(code) {
                Some(c) => dec_graphic(c).map_or(code, |mapped| mapped as u32),
                None => code,
            },
        }
    }
}

fn dec_graphic(c: char) -> Option<char> {
    Some(match c {
        '`' => '◆',
        'a' => '▒',
        'b' => '␉',
        'c' => '␌',
        'd' => '␍',
        'e' => '␊',
        'f' => '°',
        'g' => '±',
        'h' => '␤',
        'i' => '␋',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseTracking {
    None,
    X10,
    Vt200,
    Drag,
    Any,
}

/// The modes xterm exposes through `Terminal.modes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    pub application_cursor_keys: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
    pub insert: bool,
    pub mouse_tracking: MouseTracking,
    pub origin: bool,
    pub reverse_wraparound: bool,
    pub send_focus: bool,
    pub synchronized_output: bool,
    pub wraparound: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            application_cursor_keys: false,
            application_keypad: false,
            bracketed_paste: false,
            insert: false,
            mouse_tracking: MouseTracking::None,
            origin: false,
            reverse_wraparound: false,
            send_focus: false,
            synchronized_output: false,
            wraparound: true,
        }
    }
}

pub const MIN_COLS: usize = 2;
pub const MIN_ROWS: usize = 1;
/// Largest screen the emulator accepts. A hostile or buggy winsize is clamped, so memory stays
/// within `MAX_COLS * (MAX_ROWS + MAX_SCROLLBACK)` cells.
pub const MAX_COLS: usize = 2_000;
pub const MAX_ROWS: usize = 1_000;
pub const MAX_SCROLLBACK: usize = 50_000;
pub const DEFAULT_SCROLLBACK: usize = 5000;

pub struct Screen {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    scrollback: usize,
    pub(crate) normal: Buffer,
    pub(crate) alt: Buffer,
    pub(crate) alt_active: bool,
    pub(crate) cur: Attr,
    pub(crate) modes: Modes,
    pub(crate) cursor_hidden: bool,
    charsets: [Option<Charset>; 4],
    glevel: usize,
    charset: Option<Charset>,
    join: Props,
    parser: Parser,
    decoder: Utf8Decoder,
    replies: Vec<String>,
}

/// xterm `CircularList` writes through `lines.get(i)!`; an out-of-range row is a bug in this model.
macro_rules! line {
    ($buf:expr, $row:expr) => {
        $buf.lines[$row]
    };
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_scrollback(cols, rows, DEFAULT_SCROLLBACK)
    }

    pub fn with_scrollback(cols: usize, rows: usize, scrollback: usize) -> Self {
        let cols = cols.clamp(MIN_COLS, MAX_COLS);
        let rows = rows.clamp(MIN_ROWS, MAX_ROWS);
        let scrollback = scrollback.min(MAX_SCROLLBACK);
        let mut normal = Buffer::new(true, cols, rows, scrollback);
        normal.fill_viewport_rows(Attr::default());
        Self {
            cols,
            rows,
            scrollback,
            normal,
            alt: Buffer::new(false, cols, rows, scrollback),
            alt_active: false,
            cur: Attr::default(),
            modes: Modes::default(),
            cursor_hidden: false,
            charsets: [None; 4],
            glevel: 0,
            charset: None,
            join: Props(0),
            parser: Parser::default(),
            decoder: Utf8Decoder::default(),
            replies: Vec::new(),
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }
    pub fn rows(&self) -> usize {
        self.rows
    }
    pub fn modes(&self) -> Modes {
        self.modes
    }
    pub fn cursor_visible(&self) -> bool {
        !self.cursor_hidden
    }
    pub fn is_alternate(&self) -> bool {
        self.alt_active
    }
    pub fn buffer(&self) -> &Buffer {
        if self.alt_active {
            &self.alt
        } else {
            &self.normal
        }
    }
    pub fn normal_buffer(&self) -> &Buffer {
        &self.normal
    }
    pub fn alt_buffer(&self) -> &Buffer {
        &self.alt
    }
    pub fn pen(&self) -> Attr {
        self.cur
    }
    /// Replies the terminal wants sent to the application (DA, DSR, OSC colour queries), oldest first.
    pub fn take_replies(&mut self) -> Vec<String> {
        std::mem::take(&mut self.replies)
    }

    fn buf(&mut self) -> &mut Buffer {
        if self.alt_active {
            &mut self.alt
        } else {
            &mut self.normal
        }
    }

    /// Feed terminal output. One call is one xterm `write` chunk: print runs never span calls.
    pub fn write(&mut self, bytes: &[u8]) {
        let mut codes = Vec::with_capacity(bytes.len());
        self.decoder.decode(bytes, &mut codes);
        let mut parser = std::mem::take(&mut self.parser);
        parser.feed(self, &codes);
        self.parser = parser;
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.clamp(MIN_COLS, MAX_COLS);
        let rows = rows.clamp(MIN_ROWS, MAX_ROWS);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.normal.resize(cols, rows);
        self.alt.resize(cols, rows);
        self.normal.setup_tab_stops(Some(cols));
        self.alt.setup_tab_stops(Some(cols));
    }

    // ---- erase attribute, cursor helpers -------------------------------------------------------

    /// xterm `_eraseAttrData`: erasing keeps the pen's background only.
    fn erase_attr(&self) -> Attr {
        Attr {
            fg: 0,
            bg: self.cur.bg & !0xFC00_0000,
            underline_style: 0,
        }
    }

    fn restrict_cursor(&mut self, max_col: Option<usize>) {
        let max_col = max_col.unwrap_or(self.cols - 1);
        let origin = self.modes.origin;
        let rows = self.rows;
        let b = self.buf();
        b.x = b.x.min(max_col);
        b.y = if origin {
            b.y.clamp(b.scroll_top, b.scroll_bottom)
        } else {
            b.y.min(rows - 1)
        };
    }

    fn set_cursor(&mut self, x: i64, y: i64) {
        let origin = self.modes.origin;
        let (cols, rows) = (self.cols as i64, self.rows as i64);
        let b = self.buf();
        let y = if origin { b.scroll_top as i64 + y } else { y };
        let max_y = if origin {
            b.scroll_bottom as i64
        } else {
            rows - 1
        };
        let min_y = if origin { b.scroll_top as i64 } else { 0 };
        b.x = x.clamp(0, cols - 1) as usize;
        b.y = y.clamp(min_y, max_y.max(min_y)) as usize;
    }

    fn move_cursor(&mut self, dx: i64, dy: i64) {
        self.restrict_cursor(None);
        let (x, y) = (self.buf().x as i64, self.buf().y as i64);
        self.set_cursor(x + dx, y + dy);
    }

    // ---- scrolling -----------------------------------------------------------------------------

    /// xterm `BufferService.scroll`. Returns where the line that was at the region's bottom row went
    /// relative to its old absolute index (0 or -1).
    fn scroll(&mut self, erase: Attr, wrapped: bool) -> isize {
        let b = self.buf();
        let new_line = b.blank_line(erase, wrapped);
        let top_row = b.ybase + b.scroll_top;
        let bottom_row = b.ybase + b.scroll_bottom;
        let mut shift = 0;
        if b.scroll_top == 0 {
            let will_trim = b.is_full();
            if bottom_row == b.lines.len() - 1 {
                b.push_line(new_line);
            } else {
                b.splice(bottom_row + 1, 0, vec![new_line]);
            }
            if !will_trim {
                b.ybase += 1;
                b.ydisp += 1;
            } else {
                shift = -1;
            }
        } else {
            let height = bottom_row - top_row + 1;
            b.shift_elements(top_row + 1, height - 1, -1);
            b.lines[bottom_row] = new_line;
            shift = -1;
        }
        b.ydisp = b.ybase;
        shift
    }

    // ---- printing ------------------------------------------------------------------------------

    fn print_codes(&mut self, data: &[u32]) {
        let cols = self.cols;
        let rows = self.rows;
        let wrap = self.modes.wraparound;
        let insert = self.modes.insert;
        let cur = self.cur;
        let charset = self.charset;
        let erase = self.erase_attr();
        let mut preceding = self.join;
        let mut row_index = {
            let b = self.buf();
            b.ybase + b.y
        };
        {
            let b = self.buf();
            let x = b.x;
            if x > 0 && !data.is_empty() && line!(b, row_index).width(x - 1) == 2 {
                line!(b, row_index).set_cell_from_codepoint(x - 1, 0, 1, cur);
            }
        }
        for &raw in data {
            let mut code = raw;
            if code < 127
                && let Some(set) = charset
            {
                code = set.map(code);
            }
            let info = Props::of(code, preceding);
            let mut ch_width = i64::from(info.width());
            let should_join = info.should_join();
            let old_width = if should_join {
                i64::from(preceding.width())
            } else {
                0
            };
            preceding = info;
            let x = self.buf().x as i64;
            if x + ch_width - old_width > cols as i64 {
                if wrap {
                    let old_row_index = row_index;
                    let old_col = (x - old_width) as usize;
                    let (scrolls, bottom_row_before) = {
                        let b = self.buf();
                        b.x = old_width as usize;
                        b.y += 1;
                        (b.y == b.scroll_bottom + 1, b.ybase + b.scroll_bottom)
                    };
                    let mut moved_old = old_row_index;
                    if scrolls {
                        self.buf().y -= 1;
                        let shift = self.scroll(erase, true);
                        debug_assert_eq!(old_row_index, bottom_row_before);
                        moved_old = (old_row_index as isize + shift).max(0) as usize;
                    } else {
                        let b = self.buf();
                        if b.y >= rows {
                            b.y = rows - 1;
                        }
                        let at = b.ybase + b.y;
                        line!(b, at).wrapped = true;
                    }
                    let b = self.buf();
                    row_index = b.ybase + b.y;
                    let old_snapshot = line!(b, moved_old).clone();
                    if old_width > 0 {
                        line!(b, row_index).copy_cells_from(
                            &old_snapshot,
                            old_col,
                            0,
                            old_width as usize,
                            false,
                        );
                    }
                    let mut column = old_col;
                    while column < cols {
                        line!(b, moved_old).set_cell_from_codepoint(column, 0, 1, cur);
                        column += 1;
                    }
                } else {
                    self.buf().x = cols - 1;
                    if ch_width == 2 {
                        continue;
                    }
                }
            }
            let b = self.buf();
            let x = b.x;
            if should_join && x > 0 {
                let offset = if line!(b, row_index).has_width(x - 1) {
                    1
                } else {
                    2
                };
                line!(b, row_index).add_codepoint_to_cell(x - offset, code, ch_width as u8);
                let mut delta = ch_width - old_width;
                let mut at = x;
                while delta > 0 {
                    delta -= 1;
                    line!(b, row_index).set_cell_from_codepoint(at, 0, 0, cur);
                    at += 1;
                }
                b.x = at;
                continue;
            }
            if insert {
                let fill = Cell::null(cur);
                line!(b, row_index).insert_cells(x, (ch_width - old_width).max(0) as usize, &fill);
                if line!(b, row_index).width(cols - 1) == 2 {
                    line!(b, row_index).set_cell_from_codepoint(cols - 1, 0, 1, cur);
                }
            }
            line!(b, row_index).set_cell_from_codepoint(x, code, ch_width as u8, cur);
            let mut at = x + 1;
            if ch_width > 0 {
                loop {
                    ch_width -= 1;
                    if ch_width == 0 {
                        break;
                    }
                    line!(b, row_index).set_cell_from_codepoint(at, 0, 0, cur);
                    at += 1;
                }
            }
            b.x = at;
        }
        self.join = preceding;
        let b = self.buf();
        let x = b.x;
        if x < cols
            && !data.is_empty()
            && line!(b, row_index).width(x) == 0
            && !line!(b, row_index).has_content(x)
        {
            line!(b, row_index).set_cell_from_codepoint(x, 0, 1, cur);
        }
    }

    // ---- C0 / C1 -------------------------------------------------------------------------------

    fn line_feed(&mut self) {
        let erase = self.erase_attr();
        let rows = self.rows;
        let cols = self.cols;
        {
            let b = self.buf();
            b.y += 1;
        }
        let scrolls = {
            let b = self.buf();
            b.y == b.scroll_bottom + 1
        };
        if scrolls {
            self.buf().y -= 1;
            self.scroll(erase, false);
        } else {
            let b = self.buf();
            if b.y >= rows {
                b.y = rows - 1;
            } else {
                let at = b.ybase + b.y;
                line!(b, at).wrapped = false;
            }
        }
        let b = self.buf();
        if b.x >= cols {
            b.x -= 1;
        }
    }

    fn backspace(&mut self) {
        if !self.modes.reverse_wraparound {
            self.restrict_cursor(None);
            let b = self.buf();
            if b.x > 0 {
                b.x -= 1;
            }
            return;
        }
        self.restrict_cursor(Some(self.cols));
        let cols = self.cols;
        let b = self.buf();
        if b.x > 0 {
            b.x -= 1;
        } else {
            let at = b.ybase + b.y;
            if b.y > b.scroll_top
                && b.y <= b.scroll_bottom
                && b.lines.get(at).is_some_and(|line| line.wrapped)
            {
                line!(b, at).wrapped = false;
                b.y -= 1;
                b.x = cols - 1;
                let above = b.ybase + b.y;
                if line!(b, above).has_width(b.x) && !line!(b, above).has_content(b.x) {
                    b.x -= 1;
                }
            }
        }
        self.restrict_cursor(None);
    }

    fn tab(&mut self) {
        let cols = self.cols;
        let b = self.buf();
        if b.x >= cols {
            return;
        }
        b.x = b.next_stop(None);
    }

    fn index(&mut self) {
        self.restrict_cursor(None);
        let erase = self.erase_attr();
        let rows = self.rows;
        self.buf().y += 1;
        let scrolls = {
            let b = self.buf();
            b.y == b.scroll_bottom + 1
        };
        if scrolls {
            self.buf().y -= 1;
            self.scroll(erase, false);
        } else if self.buf().y >= rows {
            self.buf().y = rows - 1;
        }
        self.restrict_cursor(None);
    }

    fn reverse_index(&mut self) {
        self.restrict_cursor(None);
        let erase = self.erase_attr();
        let b = self.buf();
        if b.y == b.scroll_top {
            let height = b.scroll_bottom - b.scroll_top;
            let at = b.ybase + b.y;
            b.shift_elements(at, height, 1);
            let blank = b.blank_line(erase, false);
            b.lines[at] = blank;
        } else {
            b.y = b.y.saturating_sub(1);
            self.restrict_cursor(None);
        }
    }

    fn next_line(&mut self) {
        self.buf().x = 0;
        self.index();
    }

    // ---- CSI -----------------------------------------------------------------------------------

    fn or1(value: i32) -> i64 {
        if value == 0 { 1 } else { i64::from(value) }
    }

    fn cursor_up(&mut self, params: &Params) {
        let n = Self::or1(params.get(0));
        let b = self.buf();
        let diff = b.y as i64 - b.scroll_top as i64;
        if diff >= 0 {
            self.move_cursor(0, -diff.min(n));
        } else {
            self.move_cursor(0, -n);
        }
    }

    fn cursor_down(&mut self, params: &Params) {
        let n = Self::or1(params.get(0));
        let b = self.buf();
        let diff = b.scroll_bottom as i64 - b.y as i64;
        if diff >= 0 {
            self.move_cursor(0, diff.min(n));
        } else {
            self.move_cursor(0, n);
        }
    }

    fn cursor_position(&mut self, params: &Params) {
        let x = if params.len() >= 2 {
            Self::or1(params.get(1)) - 1
        } else {
            0
        };
        self.set_cursor(x, Self::or1(params.get(0)) - 1);
    }

    fn erase_in_buffer_line(
        &mut self,
        y: usize,
        start: usize,
        end: usize,
        clear_wrap: bool,
        protect: bool,
    ) {
        let fill = Cell::null(self.erase_attr());
        let b = self.buf();
        let at = b.ybase + y;
        let Some(line) = b.lines.get_mut(at) else {
            return;
        };
        line.replace_cells(start, end, &fill, protect);
        if clear_wrap {
            line.wrapped = false;
        }
    }

    fn reset_buffer_line(&mut self, y: usize, protect: bool) {
        let fill = Cell::null(self.erase_attr());
        let b = self.buf();
        let at = b.ybase + y;
        if let Some(line) = b.lines.get_mut(at) {
            line.fill(&fill, protect);
            line.wrapped = false;
        }
    }

    fn erase_in_display(&mut self, params: &Params, protect: bool) {
        self.restrict_cursor(Some(self.cols));
        let (rows, cols) = (self.rows, self.cols);
        let (x, y) = (self.buf().x, self.buf().y);
        match params.get(0) {
            0 => {
                self.erase_in_buffer_line(y, x, cols, x == 0, protect);
                for row in y + 1..rows {
                    self.reset_buffer_line(row, protect);
                }
            }
            1 => {
                self.erase_in_buffer_line(y, 0, x + 1, true, protect);
                if x + 1 >= cols
                    && let Some(line) = self.buf().lines.get_mut(y + 1)
                {
                    line.wrapped = false;
                }
                for row in (0..y).rev() {
                    self.reset_buffer_line(row, protect);
                }
            }
            2 => {
                for row in (0..rows).rev() {
                    self.reset_buffer_line(row, protect);
                }
            }
            3 => {
                let b = self.buf();
                let size = b.lines.len().saturating_sub(rows);
                if size > 0 {
                    for _ in 0..size {
                        b.lines.pop_front();
                    }
                    b.ybase = b.ybase.saturating_sub(size);
                    b.ydisp = b.ydisp.saturating_sub(size);
                }
            }
            _ => {}
        }
    }

    fn erase_in_line(&mut self, params: &Params, protect: bool) {
        self.restrict_cursor(Some(self.cols));
        let cols = self.cols;
        let (x, y) = (self.buf().x, self.buf().y);
        match params.get(0) {
            0 => self.erase_in_buffer_line(y, x, cols, x == 0, protect),
            1 => self.erase_in_buffer_line(y, 0, x + 1, false, protect),
            2 => self.erase_in_buffer_line(y, 0, cols, true, protect),
            _ => {}
        }
    }

    fn insert_lines(&mut self, params: &Params) {
        self.restrict_cursor(None);
        let erase = self.erase_attr();
        let rows = self.rows;
        let mut n = Self::or1(params.get(0)).min(rows as i64);
        let b = self.buf();
        if b.y > b.scroll_bottom || b.y < b.scroll_top {
            return;
        }
        let row = b.ybase + b.y;
        let bottom_offset = rows - 1 - b.scroll_bottom;
        let bottom_absolute = rows - 1 + b.ybase - bottom_offset + 1;
        while n > 0 {
            n -= 1;
            b.splice(bottom_absolute - 1, 1, Vec::new());
            let blank = b.blank_line(erase, false);
            b.splice(row, 0, vec![blank]);
        }
        b.x = 0;
    }

    fn delete_lines(&mut self, params: &Params) {
        self.restrict_cursor(None);
        let erase = self.erase_attr();
        let rows = self.rows;
        let mut n = Self::or1(params.get(0)).min(rows as i64);
        let b = self.buf();
        if b.y > b.scroll_bottom || b.y < b.scroll_top {
            return;
        }
        let row = b.ybase + b.y;
        let j = rows - 1 + b.ybase - (rows - 1 - b.scroll_bottom);
        while n > 0 {
            n -= 1;
            b.splice(row, 1, Vec::new());
            let blank = b.blank_line(erase, false);
            b.splice(j, 0, vec![blank]);
        }
        b.x = 0;
    }

    fn insert_chars(&mut self, params: &Params) {
        self.restrict_cursor(None);
        let fill = Cell::null(self.erase_attr());
        let n = Self::or1(params.get(0)) as usize;
        let b = self.buf();
        let (x, at) = (b.x, b.ybase + b.y);
        if let Some(line) = b.lines.get_mut(at) {
            line.insert_cells(x, n, &fill);
        }
    }

    fn delete_chars(&mut self, params: &Params) {
        self.restrict_cursor(None);
        let fill = Cell::null(self.erase_attr());
        let n = Self::or1(params.get(0)) as usize;
        let b = self.buf();
        let (x, at) = (b.x, b.ybase + b.y);
        if let Some(line) = b.lines.get_mut(at) {
            line.delete_cells(x, n, &fill);
        }
    }

    fn scroll_up(&mut self, params: &Params) {
        let erase = self.erase_attr();
        let mut n = Self::or1(params.get(0)).min(self.rows as i64);
        let b = self.buf();
        while n > 0 {
            n -= 1;
            b.splice(b.ybase + b.scroll_top, 1, Vec::new());
            let blank = b.blank_line(erase, false);
            b.splice(b.ybase + b.scroll_bottom, 0, vec![blank]);
        }
    }

    fn scroll_down(&mut self, params: &Params) {
        let mut n = Self::or1(params.get(0)).min(self.rows as i64);
        let b = self.buf();
        while n > 0 {
            n -= 1;
            b.splice(b.ybase + b.scroll_bottom, 1, Vec::new());
            let blank = b.blank_line(Attr::default(), false);
            b.splice(b.ybase + b.scroll_top, 0, vec![blank]);
        }
    }

    fn erase_chars(&mut self, params: &Params) {
        self.restrict_cursor(None);
        let fill = Cell::null(self.erase_attr());
        let n = Self::or1(params.get(0)) as usize;
        let b = self.buf();
        let (x, at) = (b.x, b.ybase + b.y);
        if let Some(line) = b.lines.get_mut(at) {
            line.replace_cells(x, x + n, &fill, false);
        }
    }

    fn repeat_preceding_character(&mut self, params: &Params) {
        let join = self.join;
        if join.0 == 0 {
            return;
        }
        let width = usize::from(join.width());
        let cols = self.cols.max(1);
        let b = self.buf();
        // Past the buffer's capacity a repeat only rewrites identical cells, so cap the count
        // (keeping the column phase) instead of allocating up to 2^31 code points.
        // One row holds `cols / width` repeats, and that is the period of the end state.
        let per_row = (cols / width.max(1)).max(1);
        let capacity = per_row.saturating_mul(b.max_len.max(1));
        let requested = Self::or1(params.get(0)) as usize;
        let length = if requested > capacity {
            capacity + requested % per_row
        } else {
            requested
        };
        let at = b.ybase + b.y;
        let text =
            b.x.checked_sub(width)
                .map(|x| line!(b, at).get_string(x))
                .unwrap_or_default();
        let unit: Vec<u32> = text.chars().map(|c| c as u32).collect();
        let mut data = Vec::with_capacity(unit.len() * length);
        for _ in 0..length {
            data.extend_from_slice(&unit);
        }
        self.print_codes(&data);
    }

    fn tab_clear(&mut self, params: &Params) {
        let b = self.buf();
        match params.get(0) {
            0 => {
                let x = b.x;
                b.tabs.remove(&x);
            }
            3 => b.tabs.clear(),
            _ => {}
        }
    }

    fn cursor_forward_tab(&mut self, params: &Params) {
        let cols = self.cols;
        let b = self.buf();
        if b.x >= cols {
            return;
        }
        let mut n = Self::or1(params.get(0));
        while n > 0 {
            n -= 1;
            let next = b.next_stop(None);
            if next == b.x {
                break;
            }
            b.x = next;
        }
    }

    fn cursor_backward_tab(&mut self, params: &Params) {
        let cols = self.cols;
        let b = self.buf();
        if b.x >= cols {
            return;
        }
        let mut n = Self::or1(params.get(0));
        while n > 0 {
            n -= 1;
            let prev = b.prev_stop(None);
            if prev == b.x {
                break;
            }
            b.x = prev;
        }
    }

    fn set_scroll_region(&mut self, params: &Params) {
        let rows = self.rows as i64;
        let top = Self::or1(params.get(0));
        let mut bottom = if params.len() < 2 {
            rows
        } else {
            i64::from(params.get(1))
        };
        if bottom > rows || bottom == 0 {
            bottom = rows;
        }
        if bottom > top {
            let b = self.buf();
            b.scroll_top = (top - 1) as usize;
            b.scroll_bottom = (bottom - 1) as usize;
            self.set_cursor(0, 0);
        }
    }

    fn save_cursor(&mut self) {
        let (fg, bg, charset) = (self.cur.fg, self.cur.bg, self.charset);
        let b = self.buf();
        b.saved_x = b.x;
        b.saved_y = b.ybase + b.y;
        b.saved_fg = fg;
        b.saved_bg = bg;
        b.saved_charset = charset;
    }

    fn restore_cursor(&mut self) {
        let (saved_fg, saved_bg, saved_charset) = {
            let b = self.buf();
            b.x = b.saved_x;
            b.y = b.saved_y.saturating_sub(b.ybase);
            (b.saved_fg, b.saved_bg, b.saved_charset)
        };
        self.cur.fg = saved_fg;
        self.cur.bg = saved_bg;
        self.charset = saved_charset;
        self.restrict_cursor(None);
    }

    fn soft_reset(&mut self) {
        self.cursor_hidden = false;
        let rows = self.rows;
        {
            let b = self.buf();
            b.scroll_top = 0;
            b.scroll_bottom = rows - 1;
        }
        self.cur = Attr::default();
        self.modes = Modes {
            origin: false,
            ..Modes::default()
        };
        self.charsets = [None; 4];
        self.glevel = 0;
        self.charset = None;
        let b = self.buf();
        b.saved_x = 0;
        b.saved_y = b.ybase;
        b.saved_fg = 0;
        b.saved_bg = 0;
        b.saved_charset = None;
    }

    fn full_reset(&mut self) {
        let (cols, rows, scrollback) = (self.cols, self.rows, self.scrollback);
        let replies = std::mem::take(&mut self.replies);
        *self = Screen::with_scrollback(cols, rows, scrollback);
        self.replies = replies;
    }

    // ---- SGR -----------------------------------------------------------------------------------

    fn update_color(color: u32, mode: i32, c1: i32, c2: i32, c3: i32) -> u32 {
        let mut color = color;
        if mode == 2 {
            color |= CM_RGB;
            color &= !RGB_MASK;
            color |= ((c1 as u32) & 255) << 16 | ((c2 as u32) & 255) << 8 | (c3 as u32) & 255;
        } else if mode == 5 {
            color &= !(CM_MASK | PCOLOR_MASK);
            color |= CM_P256 | (c1 as u32 & 0xFF);
        }
        color
    }

    /// xterm `_extractColor`; returns how many extra parameters were consumed.
    fn extract_color(params: &Params, pos: usize, attr: &mut Attr) -> usize {
        let mut accu = [0i32, 0, -1, 0, 0, 0];
        let mut color_space = 0usize;
        let mut advance = 0usize;
        loop {
            accu[advance + color_space] = params.get(pos + advance);
            if let Some(subs) = params.sub(pos + advance) {
                let mut i = 0;
                loop {
                    if accu[1] == 5 {
                        color_space = 1;
                    }
                    accu[advance + i + 1 + color_space] = subs[i];
                    i += 1;
                    if !(i < subs.len() && i + advance + 1 + color_space < accu.len()) {
                        break;
                    }
                }
                break;
            }
            if (accu[1] == 5 && advance + color_space >= 2)
                || (accu[1] == 2 && advance + color_space >= 5)
            {
                break;
            }
            if accu[1] != 0 {
                color_space = 1;
            }
            advance += 1;
            if !(advance + pos < params.len() && advance + color_space < accu.len()) {
                break;
            }
        }
        for slot in accu.iter_mut().skip(2) {
            if *slot == -1 {
                *slot = 0;
            }
        }
        match accu[0] {
            38 => attr.fg = Self::update_color(attr.fg, accu[1], accu[3], accu[4], accu[5]),
            48 => attr.bg = Self::update_color(attr.bg, accu[1], accu[3], accu[4], accu[5]),
            _ => {}
        }
        advance
    }

    fn process_underline(attr: &mut Attr, style: i32) {
        let style = if style == -1 || style > 5 { 1 } else { style };
        attr.underline_style = style as u8;
        attr.fg |= FG_UNDERLINE;
        if style == 0 {
            attr.fg &= !FG_UNDERLINE;
        }
        attr.update_extended();
    }

    fn process_sgr0(attr: &mut Attr) {
        attr.fg = 0;
        attr.bg = 0;
        attr.underline_style = 0;
        attr.update_extended();
    }

    fn char_attributes(&mut self, params: &Params) {
        let attr = &mut self.cur;
        if params.len() == 1 && params.get(0) == 0 {
            Self::process_sgr0(attr);
            return;
        }
        let mut i = 0;
        while i < params.len() {
            let p = params.get(i);
            match p {
                30..=37 => {
                    attr.fg &= !(CM_MASK | PCOLOR_MASK);
                    attr.fg |= CM_P16 | (p - 30) as u32;
                }
                40..=47 => {
                    attr.bg &= !(CM_MASK | PCOLOR_MASK);
                    attr.bg |= CM_P16 | (p - 40) as u32;
                }
                90..=97 => {
                    attr.fg &= !(CM_MASK | PCOLOR_MASK);
                    attr.fg |= CM_P16 | (p - 90) as u32 | 8;
                }
                100..=107 => {
                    attr.bg &= !(CM_MASK | PCOLOR_MASK);
                    attr.bg |= CM_P16 | (p - 100) as u32 | 8;
                }
                0 => Self::process_sgr0(attr),
                1 => attr.fg |= FG_BOLD,
                3 => attr.bg |= BG_ITALIC,
                4 => {
                    attr.fg |= FG_UNDERLINE;
                    let style = params.sub(i).map_or(1, |subs| subs[0]);
                    Self::process_underline(attr, style);
                }
                5 => attr.fg |= FG_BLINK,
                7 => attr.fg |= FG_INVERSE,
                8 => attr.fg |= FG_INVISIBLE,
                9 => attr.fg |= FG_STRIKETHROUGH,
                2 => attr.bg |= BG_DIM,
                21 => Self::process_underline(attr, 2),
                22 => {
                    attr.fg &= !FG_BOLD;
                    attr.bg &= !BG_DIM;
                }
                23 => attr.bg &= !BG_ITALIC,
                24 => {
                    attr.fg &= !FG_UNDERLINE;
                    Self::process_underline(attr, 0);
                }
                25 => attr.fg &= !FG_BLINK,
                27 => attr.fg &= !FG_INVERSE,
                28 => attr.fg &= !FG_INVISIBLE,
                29 => attr.fg &= !FG_STRIKETHROUGH,
                39 => {
                    attr.fg &= !(CM_MASK | RGB_MASK);
                    attr.fg |= 0;
                }
                49 => {
                    attr.bg &= !(CM_MASK | RGB_MASK);
                    attr.bg |= 0;
                }
                38 | 48 | 58 => i += Self::extract_color(params, i, attr),
                53 => attr.bg |= BG_OVERLINE,
                55 => attr.bg &= !BG_OVERLINE,
                59 => {}
                _ => {}
            }
            i += 1;
        }
    }

    // ---- modes, reports ------------------------------------------------------------------------

    fn set_mode(&mut self, params: &Params) {
        for i in 0..params.len() {
            if params.get(i) == 4 {
                self.modes.insert = true;
            }
        }
    }

    fn reset_mode(&mut self, params: &Params) {
        for i in 0..params.len() {
            if params.get(i) == 4 {
                self.modes.insert = false;
            }
        }
    }

    fn activate_alt(&mut self) {
        if self.alt_active {
            return;
        }
        let fill = self.erase_attr();
        self.alt.fill_viewport_rows(fill);
        self.alt.x = self.normal.x;
        self.alt.y = self.normal.y;
        self.alt_active = true;
    }

    fn activate_normal(&mut self) {
        if !self.alt_active {
            return;
        }
        self.normal.x = self.alt.x;
        self.normal.y = self.alt.y;
        self.alt.clear();
        self.alt_active = false;
    }

    fn set_mode_private(&mut self, params: &Params) {
        for i in 0..params.len() {
            match params.get(i) {
                1 => self.modes.application_cursor_keys = true,
                2 => {
                    self.charsets = [None; 4];
                    self.charset = self.charsets[self.glevel];
                }
                6 => {
                    self.modes.origin = true;
                    self.set_cursor(0, 0);
                }
                7 => self.modes.wraparound = true,
                45 => self.modes.reverse_wraparound = true,
                66 => self.modes.application_keypad = true,
                9 => self.modes.mouse_tracking = MouseTracking::X10,
                1000 => self.modes.mouse_tracking = MouseTracking::Vt200,
                1002 => self.modes.mouse_tracking = MouseTracking::Drag,
                1003 => self.modes.mouse_tracking = MouseTracking::Any,
                1004 => self.modes.send_focus = true,
                25 => self.cursor_hidden = false,
                1048 => self.save_cursor(),
                1049 => {
                    self.save_cursor();
                    self.activate_alt();
                }
                47 | 1047 => self.activate_alt(),
                2004 => self.modes.bracketed_paste = true,
                2026 => self.modes.synchronized_output = true,
                _ => {}
            }
        }
    }

    fn reset_mode_private(&mut self, params: &Params) {
        for i in 0..params.len() {
            match params.get(i) {
                1 => self.modes.application_cursor_keys = false,
                6 => {
                    self.modes.origin = false;
                    self.set_cursor(0, 0);
                }
                7 => self.modes.wraparound = false,
                45 => self.modes.reverse_wraparound = false,
                66 => self.modes.application_keypad = false,
                9 | 1000 | 1002 | 1003 => self.modes.mouse_tracking = MouseTracking::None,
                1004 => self.modes.send_focus = false,
                25 => self.cursor_hidden = true,
                1048 => self.restore_cursor(),
                code @ (1049 | 47 | 1047) => {
                    self.activate_normal();
                    if code == 1049 {
                        self.restore_cursor();
                    }
                }
                2004 => self.modes.bracketed_paste = false,
                2026 => self.modes.synchronized_output = false,
                _ => {}
            }
        }
    }

    fn device_status(&mut self, params: &Params, private: bool) {
        let (y, x) = (self.buf().y + 1, self.buf().x + 1);
        match (params.get(0), private) {
            (5, false) => self.replies.push("\x1b[0n".into()),
            (6, false) => self.replies.push(format!("\x1b[{y};{x}R")),
            (6, true) => self.replies.push(format!("\x1b[?{y};{x}R")),
            _ => {}
        }
    }

    fn select_charset(&mut self, collect: u32, flag: u32) {
        let level = match char::from_u32(collect) {
            Some('(') => 0,
            Some(')') | Some('-') => 1,
            Some('*') | Some('.') => 2,
            Some('+') | Some('/') => 3,
            _ => return,
        };
        if collect == u32::from(b'/') {
            return;
        }
        let set = match char::from_u32(flag) {
            Some('0') => Some(Charset::Dec),
            Some('A') => Some(Charset::Uk),
            _ => None,
        };
        self.set_gcharset(level, set);
    }

    fn set_gcharset(&mut self, level: usize, set: Option<Charset>) {
        self.charsets[level] = set;
        if self.glevel == level {
            self.charset = set;
        }
    }

    fn set_glevel(&mut self, level: usize) {
        self.glevel = level;
        self.charset = self.charsets[level];
    }

    fn screen_alignment_pattern(&mut self) {
        self.set_cursor(0, 0);
        let cur = self.cur;
        let (rows, cols) = (self.rows, self.cols);
        let cell = Cell {
            ch: u32::from(b'E'),
            combined: None,
            width: 1,
            attr: Attr {
                fg: cur.fg,
                bg: cur.bg,
                underline_style: 0,
            },
        };
        let b = self.buf();
        for offset in 0..rows {
            let row = b.ybase + b.y + offset;
            if let Some(line) = b.lines.get_mut(row) {
                line.fill(&cell, false);
                line.wrapped = false;
            }
        }
        let _ = cols;
        self.set_cursor(0, 0);
    }
}

impl Handler for Screen {
    fn print(&mut self, run: &[u32]) {
        self.print_codes(run);
    }

    fn reset_join_state(&mut self) {
        self.join = Props(0);
    }

    fn execute(&mut self, code: u32) {
        match code {
            0x0A..=0x0C => self.line_feed(),
            0x0D => self.buf().x = 0,
            0x08 => self.backspace(),
            0x09 => self.tab(),
            0x0E => self.set_glevel(1),
            0x0F => self.set_glevel(0),
            0x84 => self.index(),
            0x85 => self.next_line(),
            0x88 => {
                let b = self.buf();
                let x = b.x;
                b.tabs.insert(x);
            }
            _ => {}
        }
    }

    fn csi(&mut self, params: &Params, collect: u32, final_byte: u32) {
        let Some(final_char) = char::from_u32(final_byte) else {
            return;
        };
        match (collect, final_char) {
            (0, '@') => self.insert_chars(params),
            (0, 'A') => self.cursor_up(params),
            (0, 'B') | (0, 'e') => {
                if final_char == 'B' {
                    self.cursor_down(params)
                } else {
                    self.move_cursor(0, Self::or1(params.get(0)))
                }
            }
            (0, 'C') | (0, 'a') => self.move_cursor(Self::or1(params.get(0)), 0),
            (0, 'D') => self.move_cursor(-Self::or1(params.get(0)), 0),
            (0, 'E') => {
                self.cursor_down(params);
                self.buf().x = 0;
            }
            (0, 'F') => {
                self.cursor_up(params);
                self.buf().x = 0;
            }
            (0, 'G') | (0, '`') => {
                let y = self.buf().y as i64;
                self.set_cursor(Self::or1(params.get(0)) - 1, y);
            }
            (0, 'H') | (0, 'f') => self.cursor_position(params),
            (0, 'I') => self.cursor_forward_tab(params),
            (0, 'J') => self.erase_in_display(params, false),
            (0x3F, 'J') => self.erase_in_display(params, true),
            (0, 'K') => self.erase_in_line(params, false),
            (0x3F, 'K') => self.erase_in_line(params, true),
            (0, 'L') => self.insert_lines(params),
            (0, 'M') => self.delete_lines(params),
            (0, 'P') => self.delete_chars(params),
            (0, 'S') => self.scroll_up(params),
            (0, 'T') => self.scroll_down(params),
            (0, 'X') => self.erase_chars(params),
            (0, 'Z') => self.cursor_backward_tab(params),
            (0, 'b') => self.repeat_preceding_character(params),
            (0, 'c') => {
                if params.get(0) == 0 {
                    self.replies.push("\x1b[?1;2c".into());
                }
            }
            (0x3E, 'c') => {
                if params.get(0) == 0 {
                    self.replies.push("\x1b[>0;276;0c".into());
                }
            }
            (0, 'd') => {
                let x = self.buf().x as i64;
                self.set_cursor(x, Self::or1(params.get(0)) - 1);
            }
            (0, 'g') => self.tab_clear(params),
            (0, 'h') => self.set_mode(params),
            (0x3F, 'h') => self.set_mode_private(params),
            (0, 'l') => self.reset_mode(params),
            (0x3F, 'l') => self.reset_mode_private(params),
            (0, 'm') => self.char_attributes(params),
            (0, 'n') => self.device_status(params, false),
            (0x3F, 'n') => self.device_status(params, true),
            (0x21, 'p') => self.soft_reset(),
            (0x22, 'q') => match params.get(0) {
                1 => self.cur.bg |= BG_PROTECTED,
                0 | 2 => self.cur.bg &= !BG_PROTECTED,
                _ => {}
            },
            (0, 'r') => self.set_scroll_region(params),
            (0, 's') => self.save_cursor(),
            (0, 'u') => self.restore_cursor(),
            _ => {}
        }
    }

    fn esc(&mut self, collect: u32, final_byte: u32) {
        let Some(final_char) = char::from_u32(final_byte) else {
            return;
        };
        match (collect, final_char) {
            (0, '7') => self.save_cursor(),
            (0, '8') => self.restore_cursor(),
            (0, 'D') => self.index(),
            (0, 'E') => self.next_line(),
            (0, 'H') => {
                let b = self.buf();
                let x = b.x;
                b.tabs.insert(x);
            }
            (0, 'M') => self.reverse_index(),
            (0, '=') => self.modes.application_keypad = true,
            (0, '>') => self.modes.application_keypad = false,
            (0, 'c') => self.full_reset(),
            (0, 'n') => self.set_glevel(2),
            (0, 'o') | (0, '|') => self.set_glevel(3),
            (0, '}') => self.set_glevel(2),
            (0, '~') => self.set_glevel(1),
            (0x25, '@') | (0x25, 'G') => {
                self.set_glevel(0);
                self.set_gcharset(0, None);
            }
            (0x23, '8') => self.screen_alignment_pattern(),
            (collect, flag)
                if matches!(
                    char::from_u32(collect),
                    Some('(' | ')' | '*' | '+' | '-' | '.' | '/')
                ) && "0AB4C5RQKYE6ZH7=".contains(flag) =>
            {
                self.select_charset(collect, u32::from(flag));
            }
            _ => {}
        }
    }

    fn osc(&mut self, payload: &str, success: bool) {
        if !success {
            return;
        }
        match payload {
            "10;?" => self.replies.push("\x1b]10;rgb:ffff/ffff/ffff\x1b\\".into()),
            "11;?" => self.replies.push("\x1b]11;rgb:0000/0000/0000\x1b\\".into()),
            _ => {}
        }
    }
}
