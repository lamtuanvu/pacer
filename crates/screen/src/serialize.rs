//! Replay serializer: a port of `@xterm/addon-serialize` 0.14 `StringSerializeHandler` plus the
//! checkpoint additions of the TypeScript `Screen` (DECSTBM, DECTCEM, DECOM cursor).
use crate::buffer::Buffer;
use crate::cell::*;
use crate::term::{MouseTracking, Screen};

fn equal_fg(a: &Attr, b: &Attr) -> bool {
    a.fg_mode() == b.fg_mode() && a.fg_color() == b.fg_color()
}
fn equal_bg(a: &Attr, b: &Attr) -> bool {
    a.bg_mode() == b.bg_mode() && a.bg_color() == b.bg_color()
}
/// Everything a cell's pen can hold that erasing does not keep.
fn keeps_more_than_background(a: &Attr) -> bool {
    a.fg != 0 || a.bg & 0xFC00_0000 != 0 || a.underline_style != 0
}
fn flags(a: &Attr) -> [bool; 9] {
    [
        a.fg & FG_INVERSE != 0,
        a.fg & FG_BOLD != 0,
        a.is_underline(),
        a.bg & BG_OVERLINE != 0,
        a.fg & FG_BLINK != 0,
        a.fg & FG_INVISIBLE != 0,
        a.bg & BG_ITALIC != 0,
        a.bg & BG_DIM != 0,
        a.fg & FG_STRIKETHROUGH != 0,
    ]
}

fn diff_style(cell: &Attr, old: &Attr) -> Vec<i64> {
    let mut sgr = Vec::new();
    let fg_changed = !equal_fg(cell, old);
    let bg_changed = !equal_bg(cell, old);
    let flags_changed = flags(cell) != flags(old);
    if !(fg_changed || bg_changed || flags_changed) {
        return sgr;
    }
    if cell.is_default() {
        if !old.is_default() {
            sgr.push(0);
        }
        return sgr;
    }
    if fg_changed {
        let color = cell.fg_color();
        match cell.fg_mode() {
            CM_RGB => sgr.extend([
                38,
                2,
                (color >> 16) & 0xFF,
                (color >> 8) & 0xFF,
                color & 0xFF,
            ]),
            CM_P16 | CM_P256 => {
                // xterm writes palette colours below 16 as 30..37/90..97, which restores them as 16-colour
                // and loses a 256-colour index; keep the mode instead.
                if cell.fg_mode() == CM_P256 || color >= 16 {
                    sgr.extend([38, 5, color]);
                } else {
                    sgr.push(if color & 8 != 0 {
                        90 + (color & 7)
                    } else {
                        30 + (color & 7)
                    });
                }
            }
            _ => sgr.push(39),
        }
    }
    if bg_changed {
        let color = cell.bg_color();
        match cell.bg_mode() {
            CM_RGB => sgr.extend([
                48,
                2,
                (color >> 16) & 0xFF,
                (color >> 8) & 0xFF,
                color & 0xFF,
            ]),
            CM_P16 | CM_P256 => {
                if cell.bg_mode() == CM_P256 || color >= 16 {
                    sgr.extend([48, 5, color]);
                } else {
                    sgr.push(if color & 8 != 0 {
                        100 + (color & 7)
                    } else {
                        40 + (color & 7)
                    });
                }
            }
            _ => sgr.push(49),
        }
    }
    if flags_changed {
        let (a, b) = (flags(cell), flags(old));
        // SGR 22 clears bold and dim together, so they are written as a pair.
        let intensity_changed = a[1] != b[1] || a[7] != b[7];
        let codes = [
            (7, 27),
            (1, 22),
            (4, 24),
            (53, 55),
            (5, 25),
            (8, 28),
            (3, 23),
            (2, 22),
            (9, 29),
        ];
        for index in 0..9 {
            if index == 1 || index == 7 {
                continue;
            }
            if a[index] != b[index] {
                sgr.push(if a[index] {
                    codes[index].0
                } else {
                    codes[index].1
                });
            }
        }
        if intensity_changed {
            let need_off = (b[1] && !a[1]) || (b[7] && !a[7]);
            if need_off {
                sgr.push(22);
            }
            if a[1] && (need_off || !b[1]) {
                sgr.push(1);
            }
            if a[7] && (need_off || !b[7]) {
                sgr.push(2);
            }
        }
    }
    sgr
}

struct Ser<'a> {
    buffer: &'a Buffer,
    rows: usize,
    all_rows: Vec<String>,
    separators: Vec<String>,
    current_row: String,
    null_cell_count: usize,
    cursor_style: Attr,
    cursor_style_row: usize,
    cursor_style_col: usize,
    background_cell: Attr,
    first_row: usize,
    last_cursor_row: usize,
    last_cursor_col: usize,
    last_content_cursor_row: usize,
    last_content_cursor_col: usize,
    prev_narrow: Option<(usize, usize, &'a Cell)>,
}

impl<'a> Ser<'a> {
    fn cell(&self, row: usize, col: usize) -> Option<&'a Cell> {
        self.buffer
            .lines
            .get(row)
            .and_then(|line| line.cells.get(col))
    }

    fn row_end(&mut self, row: usize, is_last: bool) {
        if self.null_cell_count > 0 && !equal_bg(&self.cursor_style, &self.background_cell) {
            self.current_row
                .push_str(&format!("\x1b[{}X", self.null_cell_count));
            // xterm's serializer forgets rows that hold only erased cells with a background; a restore
            // must reproduce them, so they count as content and the final cursor move starts from here.
            self.last_content_cursor_row = row;
            self.last_content_cursor_col = self.last_cursor_col;
        }
        let mut separator = String::new();
        if !is_last {
            if row - self.first_row >= self.rows
                && let Some(cell) = self.cell(self.cursor_style_row, self.cursor_style_col)
            {
                self.background_cell = cell.attr;
            }
            let (Some(current), Some(next)) =
                (self.buffer.lines.get(row), self.buffer.lines.get(row + 1))
            else {
                return;
            };
            if !next.wrapped {
                separator = "\r\n".into();
                self.last_cursor_row = row + 1;
                self.last_cursor_col = 0;
            } else {
                let len = current.len();
                let this_last = &current.cells[len - 1];
                let this_second = &current.cells[len.saturating_sub(2)];
                let next_first = &next.cells[0];
                let next_wide = next_first.width > 1;
                let mut valid = false;
                let allowed = if !next_first.chars().is_empty() && next_wide {
                    self.null_cell_count <= 1
                } else {
                    self.null_cell_count == 0
                };
                if allowed {
                    if (!this_last.chars().is_empty() || this_last.width == 0)
                        && equal_bg(&this_last.attr, &next_first.attr)
                    {
                        valid = true;
                    }
                    if next_wide
                        && (!this_second.chars().is_empty() || this_second.width == 0)
                        && equal_bg(&this_last.attr, &next_first.attr)
                        && equal_bg(&this_second.attr, &next_first.attr)
                    {
                        valid = true;
                    }
                }
                if !valid {
                    separator = "-".repeat(self.null_cell_count + 1);
                    separator.push_str("\x1b[1D\x1b[1X");
                    if self.null_cell_count > 0 {
                        separator.push_str("\x1b[A");
                        // CSI 0 C and CSI 0 D move one column, so a row of only erased cells skips them.
                        let content = len - self.null_cell_count;
                        if content > 0 {
                            separator.push_str(&format!("\x1b[{content}C"));
                        }
                        separator.push_str(&format!("\x1b[{}X", self.null_cell_count));
                        if content > 0 {
                            separator.push_str(&format!("\x1b[{content}D"));
                        }
                        separator.push_str("\x1b[B");
                    }
                    self.last_content_cursor_row = row + 1;
                    self.last_content_cursor_col = 0;
                    self.last_cursor_row = row + 1;
                    self.last_cursor_col = 0;
                }
            }
        }
        self.all_rows.push(std::mem::take(&mut self.current_row));
        self.separators.push(separator);
        self.null_cell_count = 0;
    }

    fn set_pen(&mut self, attr: &Attr) {
        let sgr = diff_style(attr, &self.cursor_style);
        if !sgr.is_empty() {
            let joined: Vec<String> = sgr.iter().map(i64::to_string).collect();
            self.current_row
                .push_str(&format!("\x1b[{}m", joined.join(";")));
        }
        self.cursor_style = *attr;
    }

    /// An empty cell that keeps more than a background (xterm leaves one behind when a print run ends on the
    /// blank half of an overwritten wide character) cannot be written directly. The same mechanism builds it:
    /// a wide character over the previous cell and this one, then the previous cell's text printed over its
    /// first half with this cell's pen, which leaves this cell empty with that pen; the previous cell is
    /// then written again with its own pen.
    fn attr_cell(&mut self, previous: &'a Cell, cell: &Cell, row: usize, col: usize) {
        self.current_row.push_str("\x1b[1D\u{4e2d}\x1b[2D");
        self.set_pen(&cell.attr);
        self.current_row.push_str(&previous.chars());
        self.current_row.push_str("\x1b[1D");
        self.set_pen(&previous.attr);
        self.current_row.push_str(&previous.chars());
        let after = (col + 1).min(self.buffer.cols.saturating_sub(1));
        if after > col {
            self.current_row.push_str("\x1b[1C");
        }
        self.cursor_style_row = row;
        self.cursor_style_col = col - 1;
        self.last_content_cursor_row = row;
        self.last_cursor_row = row;
        self.last_content_cursor_col = after;
        self.last_cursor_col = after;
        self.prev_narrow = None;
    }

    /// The same for an empty cell followed by a narrow cell: xterm's print-start fix erases the first half of
    /// a wide character when a print begins on its second half, and does it with the full pen.
    fn attr_before(&mut self, empty: &Cell, next: &Cell, row: usize, col: usize) {
        if self.null_cell_count > 0 {
            if !equal_bg(&self.cursor_style, &self.background_cell) {
                self.current_row
                    .push_str(&format!("\x1b[{}X", self.null_cell_count));
            }
            self.current_row
                .push_str(&format!("\x1b[{}C", self.null_cell_count));
            self.null_cell_count = 0;
        }
        self.current_row.push('\u{4e2d}');
        self.current_row.push_str("\x1b[1D");
        self.set_pen(&empty.attr);
        self.current_row.push_str(&next.chars());
        self.current_row.push_str("\x1b[1D");
        self.set_pen(&next.attr);
        self.current_row.push_str(&next.chars());
        self.cursor_style_row = row;
        self.cursor_style_col = col + 1;
        self.last_content_cursor_row = row;
        self.last_cursor_row = row;
        self.last_content_cursor_col = col + 2;
        self.last_cursor_col = col + 2;
        self.prev_narrow = None;
    }

    fn next_cell(&mut self, cell: &'a Cell, row: usize, col: usize) {
        // A zero-width cell that holds text is a joiner or combining mark printed with nothing to join to.
        // It owns a column, so it is written after a non-print action that clears the join state.
        let loose = cell.width == 0 && !cell.chars().is_empty();
        if cell.width == 0 && !loose {
            return;
        }
        let is_empty = cell.chars().is_empty();
        if is_empty
            && cell.width == 1
            && col > 0
            && self.null_cell_count == 0
            && keeps_more_than_background(&cell.attr)
            && let Some((previous_row, previous_col, previous)) = self.prev_narrow
            && previous_row == row
            && previous_col + 1 == col
        {
            self.attr_cell(previous, cell, row, col);
            return;
        }
        let sgr = diff_style(&cell.attr, &self.cursor_style);
        let style_changed = if is_empty {
            !equal_bg(&self.cursor_style, &cell.attr)
        } else {
            !sgr.is_empty()
        };
        if style_changed {
            if self.null_cell_count > 0 {
                if !equal_bg(&self.cursor_style, &self.background_cell) {
                    self.current_row
                        .push_str(&format!("\x1b[{}X", self.null_cell_count));
                }
                self.current_row
                    .push_str(&format!("\x1b[{}C", self.null_cell_count));
                self.null_cell_count = 0;
            }
            self.last_content_cursor_row = row;
            self.last_cursor_row = row;
            self.last_content_cursor_col = col;
            self.last_cursor_col = col;
            let joined: Vec<String> = sgr.iter().map(i64::to_string).collect();
            self.current_row
                .push_str(&format!("\x1b[{}m", joined.join(";")));
            self.cursor_style = cell.attr;
            self.cursor_style_row = row;
            self.cursor_style_col = col;
        }
        if is_empty {
            self.null_cell_count += usize::from(cell.width);
        } else {
            if self.null_cell_count > 0 {
                if equal_bg(&self.cursor_style, &self.background_cell) {
                    self.current_row
                        .push_str(&format!("\x1b[{}C", self.null_cell_count));
                } else {
                    self.current_row
                        .push_str(&format!("\x1b[{}X", self.null_cell_count));
                    self.current_row
                        .push_str(&format!("\x1b[{}C", self.null_cell_count));
                }
                self.null_cell_count = 0;
            }
            if loose {
                self.current_row.push('\0');
            }
            self.current_row.push_str(&cell.chars());
            self.last_content_cursor_row = row;
            self.last_cursor_row = row;
            self.last_content_cursor_col = col + usize::from(cell.width.max(u8::from(loose)));
            self.last_cursor_col = self.last_content_cursor_col;
            self.prev_narrow = if !loose && cell.width == 1 {
                Some((row, col, cell))
            } else {
                None
            };
        }
    }
}

/// `serializeBufferByScrollback(buffer, undefined)`: every line, then the cursor and the pen.
fn serialize_buffer(buffer: &Buffer, rows: usize, pen: &Attr) -> String {
    let start = 0;
    let end = buffer.lines.len().saturating_sub(1);
    let mut ser = Ser {
        buffer,
        rows,
        all_rows: Vec::new(),
        separators: Vec::new(),
        current_row: String::new(),
        null_cell_count: 0,
        cursor_style: Attr::default(),
        cursor_style_row: 0,
        cursor_style_col: 0,
        background_cell: Attr::default(),
        first_row: start,
        last_cursor_row: start,
        last_cursor_col: 0,
        last_content_cursor_row: start,
        last_content_cursor_col: 0,
        prev_narrow: None,
    };
    for row in start..=end {
        if let Some(line) = buffer.lines.get(row) {
            let mut col = 0;
            while col < line.len() {
                let cell = &line.cells[col];
                if cell.chars().is_empty()
                    && cell.width == 1
                    && keeps_more_than_background(&cell.attr)
                {
                    let follows_content = ser.null_cell_count == 0
                        && ser
                            .prev_narrow
                            .is_some_and(|(r, c, _)| r == row && c + 1 == col && col > 0);
                    if !follows_content
                        && let Some(next) = line
                            .cells
                            .get(col + 1)
                            .filter(|n| n.width == 1 && !n.chars().is_empty())
                    {
                        ser.attr_before(cell, next, row, col);
                        col += 2;
                        continue;
                    }
                }
                ser.next_cell(cell, row, col);
                col += 1;
            }
        }
        ser.row_end(row, row == end);
    }
    let mut row_end = ser.all_rows.len();
    if buffer.lines.len() - ser.first_row <= rows {
        row_end = ser.last_content_cursor_row + 1 - ser.first_row;
        ser.last_cursor_col = ser.last_content_cursor_col;
        ser.last_cursor_row = ser.last_content_cursor_row;
    }
    let mut content = String::new();
    for index in 0..row_end.min(ser.all_rows.len()) {
        content.push_str(&ser.all_rows[index]);
        if index + 1 < row_end {
            content.push_str(&ser.separators[index]);
        }
    }
    let real_row = buffer.ybase + buffer.y;
    let real_col = buffer.x.min(buffer.cols);
    if real_row != ser.last_cursor_row || real_col != ser.last_cursor_col {
        let down = real_row as i64 - ser.last_cursor_row as i64;
        if down > 0 {
            content.push_str(&format!("\x1b[{down}B"));
        } else if down < 0 {
            content.push_str(&format!("\x1b[{}A", -down));
        }
        let right = real_col as i64 - ser.last_cursor_col as i64;
        if right > 0 {
            content.push_str(&format!("\x1b[{right}C"));
        } else if right < 0 {
            content.push_str(&format!("\x1b[{}D", -right));
        }
    }
    let sgr = diff_style(pen, &ser.cursor_style);
    if !sgr.is_empty() {
        let joined: Vec<String> = sgr.iter().map(i64::to_string).collect();
        content.push_str(&format!("\x1b[{}m", joined.join(";")));
    }
    content
}

impl Screen {
    /// An ANSI stream that rebuilds this screen (scrollback, active buffer, pen, modes, margins, cursor
    /// visibility) in any xterm-compatible terminal, including this one.
    pub fn replay(&self) -> String {
        let pen = self.pen();
        let mut content = if self.is_alternate() {
            // The normal buffer's saved cursor is what `?1049h` saved; its pen is the one to leave behind.
            let normal = self.normal_buffer();
            let saved = Attr {
                fg: normal.saved_fg,
                bg: normal.saved_bg,
                underline_style: 0,
            };
            let mut content = serialize_buffer(normal, self.rows(), &saved);
            content.push_str("\x1b[?1049h\x1b[0m\x1b[2J\x1b[H");
            content.push_str(&serialize_buffer(self.alt_buffer(), self.rows(), &pen));
            content
        } else {
            serialize_buffer(self.normal_buffer(), self.rows(), &pen)
        };
        let modes = self.modes();
        if modes.application_cursor_keys {
            content.push_str("\x1b[?1h");
        }
        if modes.application_keypad {
            content.push_str("\x1b[?66h");
        }
        if modes.bracketed_paste {
            content.push_str("\x1b[?2004h");
        }
        if modes.insert {
            content.push_str("\x1b[4h");
        }
        if modes.origin {
            content.push_str("\x1b[?6h");
        }
        if modes.reverse_wraparound {
            content.push_str("\x1b[?45h");
        }
        if modes.send_focus {
            content.push_str("\x1b[?1004h");
        }
        if !modes.wraparound {
            content.push_str("\x1b[?7l");
        }
        match modes.mouse_tracking {
            MouseTracking::None => {}
            MouseTracking::X10 => content.push_str("\x1b[?9h"),
            MouseTracking::Vt200 => content.push_str("\x1b[?1000h"),
            MouseTracking::Drag => content.push_str("\x1b[?1002h"),
            MouseTracking::Any => content.push_str("\x1b[?1003h"),
        }
        let buffer = self.buffer();
        let default_region = buffer.scroll_top == 0 && buffer.scroll_bottom + 1 == self.rows();
        if modes.origin || !default_region {
            if modes.origin {
                content.push_str("\x1b[?6l");
            }
            content.push_str(&format!(
                "\x1b[{};{}r",
                buffer.scroll_top + 1,
                buffer.scroll_bottom + 1
            ));
            if modes.origin {
                content.push_str("\x1b[?6h");
                content.push_str(&format!(
                    "\x1b[{};{}H",
                    buffer.y.saturating_sub(buffer.scroll_top) + 1,
                    buffer.x + 1
                ));
            } else {
                content.push_str(&format!("\x1b[{};{}H", buffer.y + 1, buffer.x + 1));
            }
        }
        // x equals the column count right after a write into the last column. A cursor move cannot reach
        // it, so the last cell is written again from its own column and the cursor ends in that state.
        if buffer.x >= buffer.cols {
            let line = buffer.lines.get(buffer.ybase + buffer.y);
            let mut col = buffer.cols.saturating_sub(1);
            if col > 0
                && line
                    .and_then(|l| l.cells.get(col))
                    .is_some_and(|cell| cell.width == 0)
            {
                col -= 1;
            }
            if let Some(cell) = line
                .and_then(|l| l.cells.get(col))
                .filter(|cell| cell.width > 0 && !cell.chars().is_empty())
            {
                let row = if modes.origin {
                    buffer.y.saturating_sub(buffer.scroll_top)
                } else {
                    buffer.y
                };
                let pen = self.pen();
                let set = diff_style(&cell.attr, &pen);
                let restore = diff_style(&pen, &cell.attr);
                let join = |codes: &[i64]| {
                    codes
                        .iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(";")
                };
                if !set.is_empty() {
                    content.push_str(&format!("\x1b[{}m", join(&set)));
                }
                content.push_str(&format!("\x1b[{};{}H{}", row + 1, col + 1, cell.chars()));
                if !restore.is_empty() {
                    content.push_str(&format!("\x1b[{}m", join(&restore)));
                }
            }
        }
        if !self.cursor_visible() {
            content.push_str("\x1b[?25l");
        }
        content
    }

    /// Text through the cursor row (`through_viewport` false) or the viewport's last row, soft wraps joined.
    pub fn plain(&self, through_viewport: bool) -> String {
        let buffer = self.buffer();
        let last = buffer.ybase
            + if through_viewport {
                self.rows() - 1
            } else {
                buffer.y
            };
        let mut lines: Vec<String> = Vec::new();
        for index in 0..=last {
            let Some(line) = buffer.lines.get(index) else {
                continue;
            };
            let text = line.translate_to_string(true, 0, None);
            match lines.last_mut() {
                Some(previous) if line.wrapped => previous.push_str(&text),
                _ => lines.push(text),
            }
        }
        lines.join("\n")
    }
}
