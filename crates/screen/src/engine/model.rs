//! Terminal buffer and cell model, mirroring xterm.js 6.0.0 (`Buffer`,
//! `BufferLine`) so the replay gate's `GateState` matches byte-for-byte.
//!
//! Coordinate scheme follows xterm: `x` and `y` are relative to `ybase`;
//! the absolute row of a buffer line is `ybase + y`. `ybase` counts the
//! number of lines that have scrolled out of the viewport into scrollback.

use super::attrs::*;

/// Maximum scrollback lines (xterm default, `options.scrollback`).
pub const SCROLLBACK: usize = 5000;

/// Convert a Unicode scalar value into its UTF-8 string.
pub fn codepoint_string(cp: u32) -> String {
    match char::from_u32(cp) {
        Some(c) => c.to_string(),
        None => String::from("\u{fffd}"),
    }
}

/// One display cell, mirroring xterm's `CellData`.
///
/// A wide character's glyph lives on its lead cell (`width == 2`); the
/// continuation column is a blank `width == 0` cell. Zero-width combining
/// marks are appended to the previous cell's `chars` string.
#[derive(Clone, Debug)]
pub struct Cell {
    pub chars: String,
    /// xterm `getWidth()`: 2 wide lead, 0 continuation / zero-width, else 1.
    pub width: u8,
    pub fg: i32,
    pub fg_mode: u32,
    pub bg: i32,
    pub bg_mode: u32,
    pub flags: u16,
}

impl Cell {
    pub fn new() -> Self {
        Cell {
            chars: String::new(),
            width: 1,
            fg: -1,
            fg_mode: COLOR_MODE_DEFAULT,
            bg: -1,
            bg_mode: COLOR_MODE_DEFAULT,
            flags: 0,
        }
    }
    pub fn is_blank(&self) -> bool {
        self.chars.is_empty()
    }
    pub fn set_attrs(&mut self, attr: &Attr) {
        self.fg = attr.fg;
        self.fg_mode = attr.fg_mode;
        self.bg = attr.bg;
        self.bg_mode = attr.bg_mode;
        self.flags = attr.flags;
    }
    pub fn set(&mut self, chars: &str, width: u8, attr: &Attr) {
        self.chars = chars.to_string();
        self.width = width;
        self.set_attrs(attr);
    }
    pub fn clear(&mut self) {
        self.chars.clear();
        self.width = 1;
        self.fg = -1;
        self.fg_mode = COLOR_MODE_DEFAULT;
        self.bg = -1;
        self.bg_mode = COLOR_MODE_DEFAULT;
        self.flags = 0;
    }
    /// Recover an `Attr` mirroring this cell's drawing attributes.
    pub fn to_attr(&self) -> Attr {
        Attr {
            fg: self.fg,
            fg_mode: self.fg_mode,
            bg: self.bg,
            bg_mode: self.bg_mode,
            flags: self.flags,
        }
    }
}

/// A single buffer line (`BufferLine`): column cells plus the wrap flag.
#[derive(Clone, Debug)]
pub struct Line {
    pub cells: Vec<Cell>,
    pub is_wrapped: bool,
}

impl Line {
    pub fn new(cols: usize) -> Self {
        Line {
            cells: (0..cols).map(|_| Cell::new()).collect(),
            is_wrapped: false,
        }
    }
    /// Blank the whole line with `attr` (BCE). Wrap is left untouched — callers
    /// that introduce a fresh blank line (scroll/IL/DL) clear it explicitly so
    /// an erase of a parent line does not drop the continuation flag on the
    /// next row (xterm keeps `isWrapped` there).
    pub fn blank_with(&mut self, attr: &Attr) {
        for c in self.cells.iter_mut() {
            c.clear();
            c.set_attrs(attr);
        }
    }
    /// Change the line's column count, keeping the leading cells and blanking
    /// any new columns (mirrors xterm `BufferLine.resize`, filling with `null`).
    pub fn resize_cells(&mut self, new_cols: usize, null: &Cell) {
        if new_cols > self.cells.len() {
            self.cells.resize(new_cols, null.clone());
        } else if new_cols < self.cells.len() {
            self.cells.truncate(new_cols);
        }
        if self.is_wrapped && new_cols == 0 {
            self.is_wrapped = false;
        }
    }

    /// Mirror xterm `BufferLine.getWidth`.
    pub fn get_width(&self, col: usize) -> u8 {
        self.cells.get(col).map(|c| c.width).unwrap_or(1)
    }

    /// Mirror xterm `BufferLine.hasContent`.
    pub fn has_content(&self, col: usize) -> bool {
        self.cells.get(col).map(|c| !c.chars.is_empty()).unwrap_or(false)
    }

    /// Mirror xterm `BufferLine.getTrimmedLength`.
    ///
    /// Width-0 cells count as content (so a wide glyph's trailer, or an orphaned
    /// continuation, extends the trimmed range by one column).
    pub fn get_trimmed_length(&self) -> usize {
        for i in (0..self.cells.len()).rev() {
            let w = self.cells[i].width as usize;
            if self.has_content(i) || w == 0 {
                return i + w.max(1);
            }
        }
        0
    }

    /// Mirror xterm `BufferLine.setCell`.
    pub fn set_cell(&mut self, col: usize, null: &Cell) {
        if col < self.cells.len() {
            self.cells[col] = null.clone();
        }
    }

    /// Mirror xterm `BufferLine.copyCellsFrom`.
    pub fn copy_cells_from(
        &mut self,
        src: &Line,
        src_col: usize,
        dest_col: usize,
        length: usize,
        apply_in_reverse: bool,
    ) {
        let dst_len = self.cells.len();
        let src_len = src.cells.len();
        if apply_in_reverse {
            for cell in (0..length).rev() {
                let (d, s) = (dest_col + cell, src_col + cell);
                if d < dst_len && s < src_len {
                    self.cells[d] = src.cells[s].clone();
                }
            }
        } else {
            for cell in 0..length {
                let (d, s) = (dest_col + cell, src_col + cell);
                if d < dst_len && s < src_len {
                    self.cells[d] = src.cells[s].clone();
                }
            }
        }
    }

    /// Mirror xterm `BufferLine.replaceCells`.
    pub fn replace_cells(&mut self, start: usize, end: usize, null: &Cell) {
        let len = self.cells.len();
        if start > 0 && start < len && self.get_width(start - 1) == 2 {
            self.set_cell(start - 1, null);
        }
        if end < len && end > 0 && self.get_width(end - 1) == 2 {
            self.set_cell(end, null);
        }
        let mut i = start;
        while i < end && i < len {
            self.set_cell(i, null);
            i += 1;
        }
    }
}

/// Saved cursor (DECSC / CSI s / ?1048 / ?1049).
///
/// Matches xterm.js `InputHandler.saveCursor`: only position, SGR and G0
/// charset. Origin mode, scroll margins and cursor visibility are global
/// (or per-buffer) state and are not part of the save slot.
#[derive(Clone, Debug)]
pub struct SavedCursor {
    pub x: i64,
    /// Absolute row (`ybase + y`), matching xterm's `savedY`.
    pub y: i64,
    pub attr: Attr,
}

/// One buffer: normal (with scrollback) or alternate (no scrollback).
#[derive(Clone, Debug)]
pub struct Buffer {
    /// All lines, `lines[0..ybase)` are scrollback, `lines[ybase..]` the viewport.
    pub lines: Vec<Line>,
    /// Scrollback length == index of the first viewport line.
    pub ybase: i64,
    /// Cursor row relative to `ybase` (i64 because saved cursor can hold -1).
    pub y: i64,
    /// Cursor column (may equal `cols` for the wrap-dummy position).
    pub x: usize,
    pub scroll_top: usize,
    pub scroll_bottom: usize,
    pub tabs: Vec<bool>,
    pub is_alternate: bool,
    pub cols: usize,
    pub rows: usize,
    /// Cap on `lines.len()` (xterm CircularList max length).
    pub max_len: usize,
    pub saved: Option<SavedCursor>,
    pub cur_attr: Attr,
}

impl Buffer {
    pub fn new(cols: usize, rows: usize, has_scrollback: bool, is_alternate: bool) -> Self {
        let max_len = if has_scrollback { rows + SCROLLBACK } else { rows };
        let mut lines = Vec::with_capacity(max_len.max(rows) + 1);
        for _ in 0..rows {
            lines.push(Line::new(cols));
        }
        let mut tabs = vec![false; cols.max(1)];
        let mut i = 8;
        while i < tabs.len() {
            tabs[i] = true;
            i += 8;
        }
        Buffer {
            lines,
            ybase: 0,
            y: 0,
            x: 0,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            tabs,
            is_alternate,
            cols,
            rows,
            max_len,
            saved: None,
            cur_attr: Attr::default(),
        }
    }
    pub fn abs(&self, y: i64) -> usize {
        (self.ybase + y) as usize
    }
    pub fn line(&self, abs: usize) -> &Line {
        &self.lines[abs]
    }
    pub fn line_mut(&mut self, abs: usize) -> &mut Line {
        &mut self.lines[abs]
    }
    pub fn length(&self) -> usize {
        self.lines.len()
    }
    pub fn cursor_row(&self) -> usize {
        self.abs(self.y)
    }

    /// Full-height index (xterm `index`): append a BCE-blank line at the bottom
    /// and grow scrollback by one. If the buffer is full, recycle the top line.
    pub fn scroll_up(&mut self, attr: &Attr) {
        let mut blank = Line::new(self.cols);
        blank.blank_with(attr);
        if self.length() < self.max_len {
            self.lines.push(blank);
            self.ybase += 1;
        } else {
            self.lines.remove(0);
            self.lines.push(blank);
        }
    }

    /// Full-height reverse index: insert a BCE-blank line at the top of the
    /// viewport (pushing the visible content down); the last visible line is
    /// discarded. No scrollback change.
    pub fn scroll_down(&mut self, attr: &Attr) {
        let mut blank = Line::new(self.cols);
        blank.blank_with(attr);
        let top_abs = self.ybase as usize;
        self.lines.insert(top_abs, blank);
        while self.length() > self.max_len {
            self.lines.remove(0);
            self.ybase = self.ybase.saturating_sub(1);
        }
        if self.length() > self.ybase as usize + self.rows {
            self.lines.pop();
        }
    }

    /// Scroll a (possibly partial) region up by one: every line between `top`
    /// and `bottom` moves up, and `bottom` is blanked with `attr`.
    pub fn scroll_region_up(&mut self, top: usize, bottom: usize, attr: &Attr) {
        let ybase = self.ybase as usize;
        for row in top..bottom {
            let (src, dst) = (ybase + row + 1, ybase + row);
            let src = self.line(src).clone();
            let dst = self.line_mut(dst);
            dst.cells = src.cells;
            dst.is_wrapped = src.is_wrapped;
        }
        {
            let line = self.line_mut(ybase + bottom);
            line.blank_with(attr);
            line.is_wrapped = false;
        }
    }

    /// Scroll a region down by one: every line between `bottom` and `top`
    /// moves down, and `top` is blanked with `attr`.
    pub fn scroll_region_down(&mut self, top: usize, bottom: usize, attr: &Attr) {
        let ybase = self.ybase as usize;
        for row in (top..bottom).rev() {
            let (src, dst) = (ybase + row, ybase + row + 1);
            let src = self.line(src).clone();
            let dst = self.line_mut(dst);
            dst.cells = src.cells;
            dst.is_wrapped = src.is_wrapped;
        }
        {
            let line = self.line_mut(ybase + top);
            line.blank_with(attr);
            line.is_wrapped = false;
        }
    }

    /// Erase a horizontal range `[start, end)` on row `row` with `attr`.
    /// Uses `replace_cells` so adjacent wide-character halves are cleared
    /// the same way as xterm `BufferLine.replaceCells`.
    pub fn erase_range(&mut self, row: usize, start: usize, end: usize, attr: &Attr) {
        let mut null = Cell::new();
        null.set_attrs(attr);
        self.line_mut(row).replace_cells(start, end, &null);
    }

    /// Insert `count` blank lines at viewport row `cursor_y` within region
    /// `[region_top, region_bottom]` (all viewport-relative). Shifts the rest
    /// down and drops the bottom line.
    pub fn insert_lines(
        &mut self,
        region_top: usize,
        region_bottom: usize,
        cursor_y: usize,
        count: usize,
        attr: &Attr,
    ) {
        let ybase = self.ybase as usize;
        let mut count = count;
        if count > region_bottom - region_top + 1 {
            count = region_bottom - region_top + 1;
        }
        for _ in 0..count {
            // Shift rows in [cursor_y, region_bottom-1] down by one.
            for row in (cursor_y..region_bottom).rev() {
                let src = self.line(ybase + row).clone();
                let dst = self.line_mut(ybase + row + 1);
                dst.cells = src.cells;
                dst.is_wrapped = src.is_wrapped;
            }
            {
                let line = self.line_mut(ybase + cursor_y);
                line.blank_with(attr);
                line.is_wrapped = false;
            }
        }
    }

    /// Delete `count` lines starting at viewport row `cursor_y` within region
    /// `[region_top, region_bottom]` (all viewport-relative). Shifts the rest
    /// up and fills the bottom with a blank line.
    pub fn delete_lines(
        &mut self,
        region_top: usize,
        region_bottom: usize,
        cursor_y: usize,
        count: usize,
        attr: &Attr,
    ) {
        let ybase = self.ybase as usize;
        let mut count = count;
        if count > region_bottom - region_top + 1 {
            count = region_bottom - region_top + 1;
        }
        for _ in 0..count {
            for row in cursor_y..region_bottom {
                let src = self.line(ybase + row + 1).clone();
                let dst = self.line_mut(ybase + row);
                dst.cells = src.cells;
                dst.is_wrapped = src.is_wrapped;
            }
            {
                let line = self.line_mut(ybase + region_bottom);
                line.blank_with(attr);
                line.is_wrapped = false;
            }
        }
    }

    /// Width of the cell at column `x` (0 = continuation/blank, 1, 2).
    pub fn cell_width(&self, row: usize, x: usize) -> u8 {
        if let Some(c) = self.line(row).cells.get(x) {
            c.width
        } else {
            0
        }
    }

    /// Whether the cell at `x` has content (chars) width 1..2.
    pub fn cell_has_content(&self, row: usize, x: usize) -> bool {
        self.line(row).cells.get(x).map(|c| !c.chars.is_empty()).unwrap_or(false)
    }

    /// Write a codepoint (converted to its string) into a cell, blanking
    /// first. This mirrors `setCellFromCodepoint` for width 0/1/2.
    pub fn set_cell(&mut self, row: usize, x: usize, cp: u32, width: u8, attr: &Attr) {
        if x >= self.cols {
            return;
        }
        let line = self.line_mut(row);
        if x >= line.cells.len() {
            return;
        }
        let cell = &mut line.cells[x];
        // Width-0 continuations and NUL placeholders are empty strings —
        // xterm's getChars() returns '' for both (never a U+0000 glyph).
        let text = if width == 0 || cp == 0 {
            String::new()
        } else {
            codepoint_string(cp)
        };
        cell.chars = text;
        cell.width = width;
        cell.set_attrs(attr);
    }

    /// Append a combining codepoint to the cell at `x` (width is kept).
    pub fn add_codepoint(&mut self, row: usize, x: usize, cp: u32) {
        if x >= self.cols {
            return;
        }
        if let Some(c) = self.line_mut(row).cells.get_mut(x) {
            let text = codepoint_string(cp);
            c.chars.push_str(&text);
        }
    }

    /// Insert `count` blank cells at column `x`, shifting the rest right.
    ///
    /// Mirrors xterm `BufferLine.insertCells`: splitting a wide character by
    /// inserting on its trailer clears the lead; a wide lead shifted into the
    /// last column (trailer lost) is also cleared.
    pub fn insert_cells(&mut self, row: usize, x: usize, count: usize, attr: &Attr) {
        let cols = self.cols;
        if x > 0 && x < cols && self.line(row).get_width(x - 1) == 2 {
            self.set_cell(row, x - 1, 0, 1, attr);
        }
        let line = self.line_mut(row);
        if count < cols.saturating_sub(x) {
            for col in (x..cols).rev() {
                if col + count < cols {
                    let tmp = line.cells[col].clone();
                    line.cells[col + count] = tmp;
                }
            }
            for col in x..(x + count).min(cols) {
                line.cells[col].clear();
                line.cells[col].set_attrs(attr);
            }
        } else {
            for col in x..cols {
                line.cells[col].clear();
                line.cells[col].set_attrs(attr);
            }
        }
        if cols > 0 && self.line(row).get_width(cols - 1) == 2 {
            self.set_cell(row, cols - 1, 0, 1, attr);
        }
    }

    /// Copy `count` columns from (source row, `from`) into (this row, 0),
    /// preserving the cells (via cloning).used to move joined clusters onto the
    /// first column of a wrapped line.
    pub fn copy_cells_from_row(&mut self, row: usize, src_row: usize, from: usize, count: usize) {
        for k in 0..count {
            let s = from + k;
            let d = k;
            if d < self.cols && s < self.cols {
                let v = self.line(src_row).cells[s].clone();
                let line = self.line_mut(row);
                line.cells[d] = v;
            }
        }
    }

    /// Truncate scrollback, keeping the last `scrollback` lines (used when the
    /// alternate buffer is deactivated and normal buffer may have grown).
    pub fn trim_scrollback(&mut self) {
        let keep = (self.rows + SCROLLBACK).min(self.max_len);
        while self.length() > keep {
            self.lines.remove(0);
            self.ybase -= 1;
            if self.ybase < 0 {
                self.ybase = 0;
            }
        }
    }

    /// Resize the buffer to `new_cols` x `new_rows` with xterm's reflow model.
    ///
    /// This is a functional port of xterm 6.0.0 `Buffer.resize`: column
    /// changes re-flow wrapped lines (grow unwraps, shrink re-wraps), and row
    /// changes grow/shrink the viewport while retaining scrollback. The
    /// reflow itself lives in [`super::reflow`]. Buffers without scrollback
    /// (alternate) only receive the plain row/column adjustment.
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        super::reflow::resize(self, new_cols.max(1), new_rows.max(1));
    }
}