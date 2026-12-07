//! Terminal input-operation engine: a faithful port of xterm.js 6.0.0's
//! `InputHandler`, driving [`crate::engine::model::Buffer`] through the
//! `vte` parser so the replay gate's `GateState` matches byte-for-byte.

use crate::engine::attrs::{
    Attr, FLAG_BOLD, FLAG_ITALIC, FLAG_DIM, FLAG_UNDERLINE,
    FLAG_BLINK, FLAG_INVERSE, FLAG_INVISIBLE, FLAG_STRUCK, FLAG_OVERLINE, COLOR_MODE_DEFAULT,
    COLOR_MODE_P16, COLOR_MODE_P256, COLOR_MODE_RGB,
};
use crate::engine::model::{Cell, Line, Buffer, SavedCursor};
use crate::replies::{self, Reply};

const OSC_10_ANSWER: &str = replies::OSC_10_ANSWER;
const OSC_11_ANSWER: &str = replies::OSC_11_ANSWER;

/// DEC Special Character and Line Drawing Set (table "0"), indexed by
/// code point 0x5f..=0x7e. Values are the VT100 line-drawing glyphs.
const DEC_SPECIAL: [u32; 32] = {
    let mut t = [0; 32];
    t[0] = 0x00A0; // _ - NBSP (blank)
    t[0x60 - 0x5f] = 0x25C6; // ` - diamond
    t[0x61 - 0x5f] = 0x2592; // a - checkerboard
    t[0x62 - 0x5f] = 0x2409; // b - HT
    t[0x63 - 0x5f] = 0x240C; // c - FF
    t[0x64 - 0x5f] = 0x240D; // d - CR
    t[0x65 - 0x5f] = 0x240A; // e - LF
    t[0x66 - 0x5f] = 0x00B0; // f - degree
    t[0x67 - 0x5f] = 0x00B1; // g - plus/minus
    t[0x68 - 0x5f] = 0x2424; // h - NL
    t[0x69 - 0x5f] = 0x240B; // i - VT
    t[0x6a - 0x5f] = 0x2518; // j - lower right corner
    t[0x6b - 0x5f] = 0x2510; // k - upper right corner
    t[0x6c - 0x5f] = 0x250C; // l - upper left corner
    t[0x6d - 0x5f] = 0x2514; // m - lower left corner
    t[0x6e - 0x5f] = 0x253C; // n - crossing
    t[0x6f - 0x5f] = 0x23BA; // o - scanline
    t[0x70 - 0x5f] = 0x23BB; // p - scanline
    t[0x71 - 0x5f] = 0x2500; // q - horizontal line
    t[0x72 - 0x5f] = 0x23BC; // r - scanline
    t[0x73 - 0x5f] = 0x23BD; // s - scanline
    t[0x74 - 0x5f] = 0x251C; // t - left tee
    t[0x75 - 0x5f] = 0x2524; // u - right tee
    t[0x76 - 0x5f] = 0x2534; // v - bottom tee
    t[0x77 - 0x5f] = 0x252C; // w - top tee
    t[0x78 - 0x5f] = 0x2502; // x - vertical line
    t[0x79 - 0x5f] = 0x2264; // y - <=
    t[0x7a - 0x5f] = 0x2265; // z - >=
    t[0x7b - 0x5f] = 0x03C0; // { - pi
    t[0x7c - 0x5f] = 0x2260; // | - not equal
    t[0x7d - 0x5f] = 0x00A3; // } - pound
    t[0x7e - 0x5f] = 0x00B7; // ~ - middle dot
    t
};

// ---------------------------------------------------------------------------
// Unicode char properties (faithful port of UnicodeService)
// ---------------------------------------------------------------------------

/// Create a char-property integer: `(width << 3) | (actualWidth << 1) | join`.
#[inline]
fn create_property(width: u32, actual_width: u32, join: bool) -> u32 {
    (width << 3) | ((actual_width & 3) << 1) | (u32::from(join))
}

/// Extract the actual (join-adjusted) width from a property value.
#[inline]
fn extract_width(pt: u32) -> u32 {
    (pt >> 1) & 3
}

/// Extract the join flag from a property value.
#[inline]
fn extract_join(pt: u32) -> bool {
    pt & 1 == 1
}

/// xterm `UnicodeService.charProperties(width, preceding)`.
fn char_properties(ch_width: u32, preceding: u32) -> u32 {
    let mut s = ch_width;
    let mut join = s == 0 && preceding != 0;
    if join {
        let old_width = extract_width(preceding);
        if old_width == 0 {
            join = false;
        } else if old_width > s {
            s = old_width;
        }
    }
    create_property(0, s, join)
}

// ---------------------------------------------------------------------------
// Shared terminal modes
// ---------------------------------------------------------------------------

/// Application-level modes that appear in the gate's `modes` blob.
#[derive(Clone, Debug)]
pub struct ScreenModel {
    pub normal: Buffer,
    pub alternate: Buffer,
    pub active_alt: bool,
    pub application_cursor_keys: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
    pub insert: bool,
    pub mouse_tracking: String,
    pub origin: bool,
    pub reverse_wraparound: bool,
    pub send_focus: bool,
    pub synchronized_output: bool,
    pub wrap: bool,
    pub cols: usize,
    pub rows: usize,
}

impl ScreenModel {
    pub fn new(cols: u16, rows: u16) -> Self {
        let (cols, rows) = (cols as usize, rows as usize);
        ScreenModel {
            normal: Buffer::new(cols, rows, true, false),
            alternate: Buffer::new(cols, rows, false, true),
            active_alt: false,
            application_cursor_keys: false,
            application_keypad: false,
            bracketed_paste: false,
            insert: false,
            mouse_tracking: "none".to_string(),
            origin: false,
            reverse_wraparound: false,
            send_focus: false,
            synchronized_output: false,
            wrap: true,
            cols,
            rows,
        }
    }
    pub fn buffer(&self) -> &Buffer {
        if self.active_alt {
            &self.alternate
        } else {
            &self.normal
        }
    }
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        if self.active_alt {
            &mut self.alternate
        } else {
            &mut self.normal
        }
    }
    pub fn current_saved(&self) -> &Option<SavedCursor> {
        if self.active_alt {
            panic!("use saved fields on Engine")
        }
        &self.normal.saved
    }
}

// ---------------------------------------------------------------------------
// The engine (implements vte::Perform)
// ---------------------------------------------------------------------------


#[inline]
fn cell_stride(cell: &Cell) -> usize {
    (cell.width as usize).max(1)
}

fn line_col_limit(line: &Line, cols: usize) -> usize {
    cols.min(line.cells.len())
}

/// Cell counts toward SerializeAddon paint / translateToString occupancy.
fn cell_has_paint(c: &Cell) -> bool {
    c.width > 0
        && (!c.chars.is_empty()
            || c.fg_mode != COLOR_MODE_DEFAULT
            || c.bg_mode != COLOR_MODE_DEFAULT
            || c.flags != 0)
}

fn cell_occupied(c: &Cell) -> bool {
    !c.chars.is_empty() || c.width == 0
}

/// Trim trailing empty cells like xterm `BufferLine.translateToString(true)`.
///
/// xterm always emits the cell char (or a space) then advances by `width || 1`,
/// so a wide lead skips its trailer while an orphaned width-0 cell still emits
/// a space. Trim end matches `getTrimmedLength`: last cell with chars **or**
/// width 0, at `index + (width || 1)`.
fn line_to_string(line: &Line, cols: usize) -> String {
    let col_end = line_col_limit(line, cols);
    let mut last = 0usize;
    for x in (0..col_end).rev() {
        let cell = &line.cells[x];
        if cell_occupied(cell) {
            last = x + cell_stride(cell);
            break;
        }
    }
    let end = last.min(col_end);
    let mut out = String::new();
    let mut x = 0usize;
    while x < end {
        let cell = &line.cells[x];
        if cell.chars.is_empty() {
            out.push(' ');
        } else {
            out.push_str(&cell.chars);
        }
        x += cell_stride(cell);
    }
    out
}

fn trim_trailing_charless(line: &Line, emit_last: usize) -> usize {
    let mut end = emit_last;
    while end > 0 && line.cells[end - 1].chars.is_empty() {
        end -= 1;
    }
    end
}

fn trim_wrap_pending_holdback(line: &Line, emit_last: usize) -> usize {
    let mut end = emit_last;
    while end > 0 {
        let c = &line.cells[end - 1];
        if c.chars.is_empty() {
            end -= 1;
        } else {
            end -= cell_stride(c);
            break;
        }
    }
    end
}

/// Serialize buffer lines matching xterm SerializeAddon:
/// CRLF only before a non-wrapped line; CUF for leading gaps; soft-wrap
/// continuations are emitted inline so replay recreates `is_wrapped`.
/// `wrap_pending_row`: absolute row whose last glyph is deferred to wrap-pending
/// restore (CUP to cols-1 + re-print). `None` when the cursor is not wrap-pending.
fn serialize_buffer_lines(
    b: &Buffer,
    cols: usize,
    _skip_leading_home: bool,
    wrap_pending_row: Option<usize>,
) -> String {
    let mut ansi = String::new();
    let mut current = Attr::default();
    let len = b.length();

    // Trim trailing blank lines (SerializeAddon does not emit them). Attributed
    // empty cells (BCE backgrounds) count as content.
    let mut last_painted = None;
    for abs in (0..len).rev() {
        let line = b.line(abs);
        if line.cells.iter().any(cell_has_paint) {
            last_painted = Some(abs);
            break;
        }
    }
    // Scrollback buffers must keep trailing blank viewport rows so baseY
    // round-trips; sparse screens without history still trim.
    let last_content = if b.ybase > 0 {
        Some(len.saturating_sub(1))
    } else {
        last_painted
    };
    let Some(last_content) = last_content else {
        return ansi;
    };

    for abs in 0..=last_content {
        let line = b.line(abs);
        let col_end = line_col_limit(line, cols);

        let mut first = None;
        let mut last = 0usize;
        for x in 0..col_end {
            let c = &line.cells[x];
            if cell_has_paint(c) {
                if first.is_none() {
                    first = Some(x);
                }
                last = x + cell_stride(c);
            }
        }

        // Soft-wrap next rows: trailing no-char cells (including BCE blanks) must
        // stay out of the emitted span so SerializeAddon's pad-and-erase wrap can
        // own them. Otherwise ECH+CUF into col cols-1 leaves wrap-pending and the
        // continuation's first glyph lands on this row.
        let next_wrapped = abs < last_content && b.line(abs + 1).is_wrapped;
        let mut emit_last = last;
        if next_wrapped {
            emit_last = trim_trailing_charless(line, emit_last);
        }
        // Wrap-pending cursor: hold back the final glyph so the trailing CUP +
        // re-print is the only writer — otherwise the glyph is emitted twice and
        // the second print wraps into the next row inside DECSTBM.
        if wrap_pending_row == Some(abs) && emit_last == cols {
            emit_last = trim_wrap_pending_holdback(line, emit_last);
        }

        let emit_end = emit_last.min(col_end);
        if let Some(start_x) = first {
            if start_x < emit_last {
                if start_x > 0 {
                    ansi.push_str(&format!("\x1b[{start_x}C"));
                }

                let mut x = start_x;
                while x < emit_end {
                    let cell = &line.cells[x];
                    // Width-0 cells are not painted content (wide trailers are skipped
                    // via the lead's `width` advance). Orphaned width-0 cells still
                    // occupy a column in translateToString / restore, so count them in
                    // CUF gaps rather than dropping the column.
                    if !cell_has_paint(cell) {
                        // Unpainted gap: CUF forward (leaves the cell empty/default).
                        let mut gap = 1usize;
                        let mut nx = x + 1;
                        while nx < emit_end && !cell_has_paint(&line.cells[nx]) {
                            gap += 1;
                            nx += 1;
                        }
                        ansi.push_str(&format!("\x1b[{gap}C"));
                        x = nx;
                        continue;
                    }
                    let attr = cell.to_attr();
                    if attr.flags != current.flags
                        || attr.fg != current.fg
                        || attr.bg != current.bg
                        || attr.fg_mode != current.fg_mode
                        || attr.bg_mode != current.bg_mode
                    {
                        ansi.push_str(&sgr_sequence(&attr));
                        current = attr.clone();
                    }
                    if cell.chars.is_empty() {
                        // Painted blank (BCE): erase-chars keeps chars empty while
                        // applying the current background (matches SerializeAddon/ECH).
                        let mut n = 1usize;
                        let mut nx = x + 1;
                        while nx < emit_end {
                            let c = &line.cells[nx];
                            if c.width > 0
                                && c.chars.is_empty()
                                && c.fg == current.fg
                                && c.bg == current.bg
                                && c.fg_mode == current.fg_mode
                                && c.bg_mode == current.bg_mode
                                && c.flags == current.flags
                            {
                                n += 1;
                                nx += 1;
                            } else {
                                break;
                            }
                        }
                        // ECH does not move the cursor; advance with CUF so subsequent
                        // glyphs on this line land in the right column (and so a
                        // soft-wrapped continuation stays column-aligned on restore).
                        ansi.push_str(&format!("\x1b[{n}X\x1b[{n}C"));
                        x = nx;
                        continue;
                    }
                    ansi.push_str(&cell.chars);
                    x += cell_stride(cell);
                }
            }
        }

        // Row separator — port of SerializeAddon `_rowEnd` wrap handling.
        // Soft-wrapped next rows cannot use CRLF; if this row has trailing
        // empty columns, pad-and-erase so the wrap lands on the next row
        // without stealing its first glyph into col cols-1.
        if abs < last_content {
            let next = b.line(abs + 1);
            if next.is_wrapped {
                let null_cell_count = cols.saturating_sub(emit_last);
                let next_first = next.cells.first();
                let next_wide = next_first.map(|c| c.width > 1).unwrap_or(false);
                let last_cell = line.cells.get(cols.saturating_sub(1));
                let second_last = line.cells.get(cols.saturating_sub(2));
                let last_occupied = last_cell.map(cell_occupied).unwrap_or(false);
                let second_occupied = second_last.map(cell_occupied).unwrap_or(false);
                let null_ok = if next_wide {
                    null_cell_count <= 1
                } else {
                    null_cell_count == 0
                };
                // SerializeAddon also requires the wrapping cell's bg to match
                // the next row's first cell; we approximate with occupancy.
                let natural = null_ok && last_occupied && (!next_wide || second_occupied);
                if !natural {
                    // Cursor is at `emit_last` after content (or col 0 if this row
                    // had no emitted glyphs). Bring it to the null region, apply
                    // trailing BCE via ECH, then pad-and-erase to force the wrap.
                    let emitted_content = first.map(|s| s < emit_last).unwrap_or(false);
                    if !emitted_content && emit_last > 0 {
                        ansi.push_str(&format!("\x1b[{emit_last}C"));
                    }
                    if null_cell_count > 0 {
                        if let Some(trail) = line.cells.get(emit_last) {
                            let attr = trail.to_attr();
                            if attr.bg_mode != COLOR_MODE_DEFAULT || attr.flags != 0 {
                                ansi.push_str(&sgr_sequence(&attr));
                                current = attr;
                            }
                        }
                        ansi.push_str(&format!("\x1b[{null_cell_count}X"));
                    }
                    if !current.is_default() {
                        ansi.push_str("\x1b[0m");
                        current = Attr::default();
                    }
                    // Always land on the next row: null+1 dashes wrap when null>0,
                    // but null==0 only sets wrap-pending — print a second dash so
                    // CUB+ECH runs on the continuation row, then erase the filler
                    // on this row too (SerializeAddon skips that for null==0 and
                    // relies on bg matching; we can't).
                    let pad = (null_cell_count + 1).max(2);
                    for _ in 0..pad {
                        ansi.push('-');
                    }
                    ansi.push_str("\x1b[1D\x1b[1X");
                    let erase_prev = pad - 1; // dashes that landed on this row
                    ansi.push_str("\x1b[A");
                    ansi.push_str(&format!("\x1b[{}C", cols - erase_prev));
                    if let Some(trail) = line.cells.get(emit_last.min(cols.saturating_sub(1))) {
                        let attr = trail.to_attr();
                        if attr.bg_mode != COLOR_MODE_DEFAULT || attr.flags != 0 {
                            ansi.push_str(&sgr_sequence(&attr));
                            current = attr;
                        }
                    }
                    ansi.push_str(&format!("\x1b[{erase_prev}X"));
                    if !current.is_default() {
                        ansi.push_str("\x1b[0m");
                        current = Attr::default();
                    }
                    ansi.push_str(&format!("\x1b[{}D", cols - erase_prev));
                    ansi.push_str("\x1b[B");
                }
            } else {
                ansi.push_str("\r\n");
            }
        }
    }
    if !current.is_default() {
        ansi.push_str("\x1b[0m");
    }
    ansi
}

fn sgr_sequence(attr: &Attr) -> String {
    if attr.is_default() {
        return "\x1b[0m".to_string();
    }
    let mut parts: Vec<String> = vec!["0".to_string()];
    if attr.flags & FLAG_BOLD != 0 { parts.push("1".into()); }
    if attr.flags & FLAG_DIM != 0 { parts.push("2".into()); }
    if attr.flags & FLAG_ITALIC != 0 { parts.push("3".into()); }
    if attr.flags & FLAG_UNDERLINE != 0 { parts.push("4".into()); }
    if attr.flags & FLAG_BLINK != 0 { parts.push("5".into()); }
    if attr.flags & FLAG_INVERSE != 0 { parts.push("7".into()); }
    if attr.flags & FLAG_INVISIBLE != 0 { parts.push("8".into()); }
    if attr.flags & FLAG_STRUCK != 0 { parts.push("9".into()); }
    if attr.flags & FLAG_OVERLINE != 0 { parts.push("53".into()); }
    match attr.fg_mode {
        COLOR_MODE_P16 if attr.fg < 8 => parts.push((30 + attr.fg).to_string()),
        COLOR_MODE_P16 if attr.fg < 16 => parts.push((90 + attr.fg - 8).to_string()),
        COLOR_MODE_P16 => parts.push(format!("38;5;{}", attr.fg & 0xff)),
        COLOR_MODE_P256 => parts.push(format!("38;5;{}", attr.fg & 0xff)),
        COLOR_MODE_RGB => {
            let r = (attr.fg >> 16) & 0xff;
            let g = (attr.fg >> 8) & 0xff;
            let bv = attr.fg & 0xff;
            parts.push(format!("38;2;{};{};{}", r, g, bv));
        }
        _ => {}
    }
    match attr.bg_mode {
        COLOR_MODE_P16 if attr.bg < 8 => parts.push((40 + attr.bg).to_string()),
        COLOR_MODE_P16 if attr.bg < 16 => parts.push((100 + attr.bg - 8).to_string()),
        COLOR_MODE_P16 => parts.push(format!("48;5;{}", attr.bg & 0xff)),
        COLOR_MODE_P256 => parts.push(format!("48;5;{}", attr.bg & 0xff)),
        COLOR_MODE_RGB => {
            let r = (attr.bg >> 16) & 0xff;
            let g = (attr.bg >> 8) & 0xff;
            let bv = attr.bg & 0xff;
            parts.push(format!("48;2;{};{};{}", r, g, bv));
        }
        _ => {}
    }
    format!("\x1b[{}m", parts.join(";"))
}

pub struct Engine {
    pub model: ScreenModel,
    pub replies: Vec<Reply>,
    pub cursor_visible: bool,
    /// Gate-only "observed" cursor visibility, mirroring the oracle
    /// recorder's `?25` observer shim (`scripts/replay-gate/oracle.ts`).
    /// Updated only on `?25 h/l` and hard reset — NOT by `?1049`
    /// save/restore and NOT by resize.
    pub observed_cursor_visible: bool,
    /// Gate-only "observed" scroll margins, mirroring the recorder's
    /// DECSTBM observer shim. Updated only on CSI `r` (raw param check) and
    /// hard reset — NOT by resize (the TS recorder never re-reads margins).
    pub observed_scroll_top: usize,
    pub observed_scroll_bottom: usize,
    /// Persistent escape-sequence parser so control sequences split across
    /// `output` chunk boundaries parse correctly (the gate feeds in chunks).
    pub parser: vte::Parser,
    /// Preceding join state (xterm `_parser.precedingJoinState` per buffer).
    grapheme_normal: u32,
    grapheme_alt: u32,
    pub saved_normal: Option<SavedCursor>,
    pub saved_alt: Option<SavedCursor>,
    /// Currently designated G0 charset (0 = UTF-8/ASCII, 2 = DEC Special
    /// Graphics line drawing). Only G0 slot is modeled, matching the gate's
    /// `\x1b(0` usage in continue-charset.
    pub g0_charset: u8,
}

impl Engine {
    pub fn new(cols: u16, rows: u16) -> Self {
        Engine {
            model: ScreenModel::new(cols, rows),
            replies: Vec::new(),
            cursor_visible: true,
            observed_cursor_visible: true,
            observed_scroll_top: 0,
            observed_scroll_bottom: rows.saturating_sub(1) as usize,
            parser: vte::Parser::new(),
            grapheme_normal: 0,
            grapheme_alt: 0,
            saved_normal: None,
            saved_alt: None,
            g0_charset: 0,
        }
    }

    pub fn buffer(&self) -> &Buffer {
        self.model.buffer()
    }
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.model.buffer_mut()
    }

    /// BCE erase/fill attribute: current background only (xterm erase attr).
    fn erase_attr(&self) -> Attr {
        Attr::erase_from(&self.buffer().cur_attr)
    }

    fn grapheme(&self) -> u32 {
        if self.model.active_alt {
            self.grapheme_alt
        } else {
            self.grapheme_normal
        }
    }
    fn grapheme_mut(&mut self) -> &mut u32 {
        if self.model.active_alt {
            &mut self.grapheme_alt
        } else {
            &mut self.grapheme_normal
        }
    }

    /// Feed bytes through the persistent parser, then flush and return replies.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<Reply> {
        let before = self.replies.len();
        // Use mem::replace to avoid double-mutable-borrow (parser.advance takes &mut self for both parser and performer)
        // The temporary Parser::new() is discarded when we restore the real parser.
        let mut parser = std::mem::replace(&mut self.parser, vte::Parser::new());
        for &byte in bytes {
            parser.advance(self, byte);
        }
        self.parser = parser;
        if self.replies.len() > before {
            self.replies.drain(before..).collect()
        } else {
            Vec::new()
        }
    }

    /// Resize both buffers with xterm reflow semantics.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.model.normal.resize(cols.max(1), rows.max(1));
        self.model.alternate.resize(cols.max(1), rows.max(1));
        self.model.cols = cols.max(1);
        self.model.rows = rows.max(1);
    }

    /// Get the number of columns.
    pub fn cols(&self) -> u16 {
        self.model.cols as u16
    }

    /// Get the number of rows.
    pub fn rows(&self) -> u16 {
        self.model.rows as u16
    }

    /// Generate the ANSI sequence representing the current screen state.
    /// This matches the TypeScript `Screen.snapshot().screenAnsi` semantics.
    pub fn checkpoint_ansi(&self) -> String {
        let mut ansi = String::new();
        let b = self.buffer();
        let cols = self.cols() as usize;
        let wrap_pending_row = (b.x >= cols && cols > 0).then(|| b.cursor_row());

        // Alternate buffer: SerializeAddon emits normal content, then ?1049h, then alt.
        if self.model.active_alt {
            ansi.push_str(&serialize_buffer_lines(&self.model.normal, cols, false, None));
            ansi.push_str("\x1b[?1049h");
            ansi.push_str("\x1b[H");
            ansi.push_str(&serialize_buffer_lines(b, cols, true, wrap_pending_row));
        } else {
            ansi.push_str(&serialize_buffer_lines(b, cols, false, wrap_pending_row));
        }

        // Modes and cursor — emitted after content, matching SerializeAddon + screen.ts patches.
        // Use the *active buffer* margins for DECSTBM/origin CUP. The gate's
        // observed scrollTop/Bottom can lag (e.g. after ?1049h resets buffer
        // margins to the full viewport while the CSI-r observer keeps the old
        // region); replaying the stale observed region would clamp CUP away
        // from a live cursor that sits outside it.
        let rows_usize = self.rows() as usize;
        let buf_top = b.scroll_top;
        let buf_bottom = b.scroll_bottom;
        let margins_emit = (buf_top > 0 || buf_bottom + 1 < rows_usize) && buf_bottom < rows_usize;
        if margins_emit {
            if self.model.origin {
                ansi.push_str("\x1b[?6l");
            }
            ansi.push_str(&format!("\x1b[{};{}r", buf_top + 1, buf_bottom + 1));
            if self.model.origin {
                ansi.push_str("\x1b[?6h");
                let cy = (b.y.max(0) as usize).saturating_sub(buf_top) + 1;
                ansi.push_str(&format!("\x1b[{};{}H", cy, b.x + 1));
            }
        } else if self.model.origin {
            ansi.push_str("\x1b[?6h");
        }

        if self.model.insert {
            ansi.push_str("\x1b[4h");
        }
        if !self.model.wrap {
            ansi.push_str("\x1b[?7l");
        }
        if self.model.reverse_wraparound {
            ansi.push_str("\x1b[?45h");
        }
        if self.model.application_cursor_keys {
            ansi.push_str("\x1b[?1h");
        }
        if self.model.application_keypad {
            ansi.push_str("\x1b[?66h");
        }
        if self.model.bracketed_paste {
            ansi.push_str("\x1b[?2004h");
        }
        if self.model.send_focus {
            ansi.push_str("\x1b[?1004h");
        }
        match self.model.mouse_tracking.as_str() {
            "x10" => ansi.push_str("\x1b[?1000h"),
            "drag" => ansi.push_str("\x1b[?1002h"),
            "any" => ansi.push_str("\x1b[?1003h"),
            _ => {}
        }

        // Final cursor. CSI H clamps to cols-1, so a wrap-pending cursor
        // (x == cols) is restored by CUP to the last column and re-printing
        // that cell's glyph — the only ANSI way to advance to x == cols after
        // DECSTBM/DECOM have homed the cursor.
        let need_origin_cup = self.model.origin && margins_emit;
        let cols_u = self.cols() as usize;
        let cy = b.y.max(0) as usize;
        if b.x >= cols_u && cols_u > 0 {
            let row = b.cursor_row();
            let cell = b.line(row).cells.get(cols_u - 1).cloned();
            ansi.push_str(&format!("\x1b[{};{}H", cy + 1, cols_u));
            if let Some(cell) = cell {
                if !cell.chars.is_empty() && cell.width > 0 {
                    let attr = cell.to_attr();
                    if !attr.is_default() {
                        ansi.push_str(&sgr_sequence(&attr));
                    }
                    ansi.push_str(&cell.chars);
                    if !attr.is_default() {
                        ansi.push_str("\x1b[0m");
                    }
                }
            }
        } else if !need_origin_cup {
            ansi.push_str(&format!("\x1b[{};{}H", cy + 1, b.x + 1));
        }

        if !self.observed_cursor_visible {
            ansi.push_str("\x1b[?25l");
        }
        ansi
    }

    /// Restore screen state from an ANSI sequence.
    pub fn restore(&mut self, cols: u16, rows: u16, ansi: &[u8]) {
        // Fresh screen at the requested size, then replay the checkpoint bytes.
        *self = Self::new(cols, rows);
        let _ = self.output(ansi);
    }

    /// Get plain text representation.
    ///
    /// Matches `src/session/screen.ts` `plain()`: absolute rows `0..=baseY+cursorY`
    /// (or `0..=baseY+rows-1` through the viewport), joining wrapped lines.
    pub fn plain(&self, through_viewport: bool) -> String {
        let b = self.buffer();
        let cols = self.cols() as usize;
        let end = if through_viewport {
            b.ybase as usize + self.rows() as usize - 1
        } else {
            b.ybase as usize + b.y.max(0) as usize
        };
        let mut lines: Vec<String> = Vec::new();
        for abs in 0..=end {
            if abs >= b.lines.len() {
                continue;
            }
            let line = &b.lines[abs];
            let text = line_to_string(line, cols);
            if line.is_wrapped && !lines.is_empty() {
                if let Some(last) = lines.last_mut() {
                    last.push_str(&text);
                }
            } else {
                lines.push(text);
            }
        }
        lines.join("\n")
    }

    /// Get gate state for testing — full scrollback + viewport, matching
    /// `scripts/replay-gate/state.ts` `terminalState()`.
    pub fn gate_state(&self) -> serde_json::Value {
        let b = self.buffer();
        let cols = self.cols() as usize;
        let mut rows_json = Vec::with_capacity(b.length());

        for abs in 0..b.length() {
            let line = b.line(abs);
            let mut runs: Vec<serde_json::Value> = Vec::new();
            let mut last_key: Option<(String, u8, i32, i32, i32, i32, u16)> = None;
            let mut last_count = 0usize;

            for x in 0..cols {
                let cell = line.cells.get(x);
                let chars = cell.map(|c| c.chars.clone()).unwrap_or_default();
                let width = cell.map(|c| c.width).unwrap_or(1);
                let fg_mode = cell.map(|c| c.fg_mode).unwrap_or(COLOR_MODE_DEFAULT);
                let bg_mode = cell.map(|c| c.bg_mode).unwrap_or(COLOR_MODE_DEFAULT);
                let fg = match fg_mode {
                    COLOR_MODE_DEFAULT => -1,
                    COLOR_MODE_P256 => cell.map(|c| c.fg & 0xff).unwrap_or(0),
                    _ => cell.map(|c| c.fg).unwrap_or(-1),
                };
                let bg = match bg_mode {
                    COLOR_MODE_DEFAULT => -1,
                    COLOR_MODE_P256 => cell.map(|c| c.bg & 0xff).unwrap_or(0),
                    _ => cell.map(|c| c.bg).unwrap_or(-1),
                };
                let flags = cell.map(|c| c.flags).unwrap_or(0);
                let key = (chars, width, fg_mode as i32, fg, bg_mode as i32, bg, flags);
                if last_key.as_ref() == Some(&key) {
                    last_count += 1;
                } else {
                    if last_count > 0 {
                        if let Some(k) = last_key.take() {
                            runs.push(serde_json::json!([last_count, k.0, k.1, k.2, k.3, k.4, k.5, k.6]));
                        }
                    }
                    last_count = 1;
                    last_key = Some(key);
                }
            }
            if last_count > 0 {
                if let Some(k) = last_key.take() {
                    runs.push(serde_json::json!([last_count, k.0, k.1, k.2, k.3, k.4, k.5, k.6]));
                }
            }
            rows_json.push(serde_json::json!([line.is_wrapped, runs]));
        }

        let base_y = b.ybase.max(0) as usize;
        serde_json::json!({
            "cursorVisible": self.observed_cursor_visible,
            "type": if self.model.active_alt { "alternate" } else { "normal" },
            "cursorX": b.x,
            "cursorY": b.y.max(0) as usize,
            "baseY": base_y,
            "viewportY": base_y,
            // Publish the active buffer's margins, not the CSI-r observer.
            // `?1049` / resize reset buffer margins without emitting CSI r, so
            // the observer can lag and disagree with cursorY; SerializeAddon
            // round-trips cannot recreate that pair.
            "scrollTop": b.scroll_top,
            "scrollBottom": b.scroll_bottom,
            "modes": {
                "applicationCursorKeysMode": self.model.application_cursor_keys,
                "applicationKeypadMode": self.model.application_keypad,
                "bracketedPasteMode": self.model.bracketed_paste,
                "insertMode": self.model.insert,
                "mouseTrackingMode": self.model.mouse_tracking,
                "originMode": self.model.origin,
                "reverseWraparoundMode": self.model.reverse_wraparound,
                "sendFocusMode": self.model.send_focus,
                "synchronizedOutputMode": self.model.synchronized_output,
                "wraparoundMode": self.model.wrap,
            },
            "rows": rows_json,
        })
    }

    // ------------------------------------------------------------------
    // Print (faithful port of xterm's `print`)
    // ------------------------------------------------------------------

    /// Convert and lay a single UTF-8 codepoint onto the screen.
    fn print_codepoint(&mut self, cp: u32) {
        // Apply the DEC Special Graphics (line drawing) charset when G0 is
        // designated as the "0" table via `\x1b(0`.
        let cp = if self.g0_charset == 2 && cp >= 0x5f && cp <= 0x7e {
            DEC_SPECIAL[cp as usize - 0x5f]
        } else {
            cp
        };
        let cols = self.model.cols;
        let wrap = self.model.wrap;
        let insert = self.model.insert;
        let attr = self.buffer().cur_attr.clone();
        let fill = Attr::erase_from(&attr);
        let ch_width = crate::width::width(cp);
        let pt = char_properties(ch_width as u32, self.grapheme());
        let r = extract_width(pt) as usize; // result width (0,1,2)
        let join = extract_join(pt);
        // m = width of the preceding grapheme if joining.
        let m = if join { extract_width(self.grapheme()) as usize } else { 0 };

        // xterm `print`: about to write at `x` — if the previous cell is a
        // wide lead whose trailer sits at `x`, clear that lead first.
        {
            let b = self.buffer_mut();
            if b.x > 0 {
                let row = b.cursor_row();
                if b.cell_width(row, b.x - 1) == 2 {
                    b.set_cell(row, b.x - 1, 0, 1, &attr);
                }
            }
        }

        let x = self.buffer().x;
        if x + r.saturating_sub(m) > cols {
            if wrap {
                let old_x = x;
                let t = x.saturating_sub(m);
                // Move to the next line (scroll at bottom margin).
                self.down_wrap_line();
                let row = self.buffer().cursor_row();
                if m > 0 {
                    // carry the joined cells to the first columns.
                    let src_row = row.saturating_sub(1);
                    self.buffer_mut().copy_cells_from_row(row, src_row, t, m);
                }
                let b = self.buffer_mut();
                b.x = m;
                // Blank the remaining columns of the old line from t..cols.
                let old_row = b.y - 1;
                if old_row >= 0 && t < cols {
                    let old_abs = b.abs(old_row);
                    b.erase_range(old_abs, t, cols, &fill);
                }
                let _ = old_x;
            } else {
                let b = self.buffer_mut();
                if b.x > 0 {
                    b.x = cols - 1;
                }
                if r == 2 {
                    return;
                }
            }
        }

        // Combining: append to the previous cell.
        if join && self.buffer().x != 0 {
            let x = self.buffer().x;
            let row = self.buffer().cursor_row();
            let prev_w = self.buffer().cell_width(row, x - 1);
            let target = if prev_w != 0 { x - 1 } else { x - 2 };
            if target < cols {
                self.buffer_mut().add_codepoint(row, target, cp);
                // xterm keeps x unchanged for combining.
                return;
            }
        }

        // Insert mode: vacated cells are BCE-blank; the new glyph uses cur_attr.
        // Wide-char neighbor cleanup lives inside `insert_cells` (xterm
        // `BufferLine.insertCells`); do not pre-clobber the trailer here.
        if insert {
            let b = self.buffer();
            let (row, x) = (b.cursor_row(), b.x);
            let fill = Attr::erase_from(&b.cur_attr);
            self.buffer_mut().insert_cells(row, x, r.saturating_sub(m), &fill);
        }

        // Write the base width cells.
        let (row, x) = (self.buffer().cursor_row(), self.buffer().x);
        if r >= 1 {
            self.buffer_mut().set_cell(row, x, cp, r as u8, &attr);
            self.buffer_mut().x = x + 1;
        }
        // Continuation/blank cells for width 2.
        if r == 2 {
            let (row, x) = (self.buffer().cursor_row(), self.buffer().x);
            self.buffer_mut().set_cell(row, x, 0, 0, &attr);
            self.buffer_mut().x = x + 1;
        }

        // xterm `print` trailer cleanup: an empty width-0 cell under the
        // cursor (orphaned right half after a partial overwrite) becomes a
        // normal empty width-1 cell.
        {
            let b = self.buffer_mut();
            let x = b.x;
            if x < cols {
                let row = b.cursor_row();
                if b.cell_width(row, x) == 0 && !b.cell_has_content(row, x) {
                    b.set_cell(row, x, 0, 1, &attr);
                }
            }
        }

        // Record the join-state for the following scalar.
        *self.grapheme_mut() = pt;
    }

    /// Move the cursor to the next line for a wrap, scrolling at the bottom
    /// margin, and mark the destination line as wrapped (including the blank
    /// line introduced by a scroll — xterm `scroll(eraseAttr, true)`).
    ///
    /// Mirrors xterm `print` wrap: `y++`, then either scroll when landing on
    /// `scrollBottom+1`, or clamp at the last row and always set `isWrapped`
    /// on the destination (even when the cursor was already below the scroll
    /// region on the final row).
    fn down_wrap_line(&mut self) {
        let b = self.buffer();
        let sb = b.scroll_bottom as i64;
        let rows = b.rows as i64;
        let top = b.scroll_top as i64;
        let full = top == 0 && sb == rows - 1;
        let attr = Attr::erase_from(&b.cur_attr);
        let is_alt = b.is_alternate;
        {
            let b = self.buffer_mut();
            b.y += 1;
            if b.y == sb + 1 {
                b.y -= 1;
                if full && !is_alt {
                    b.scroll_up(&attr);
                } else {
                    b.scroll_region_up(top as usize, sb as usize, &attr);
                }
            } else if b.y >= rows {
                b.y = rows - 1;
            }
        }
        let row = self.buffer().cursor_row();
        self.buffer_mut().line_mut(row).is_wrapped = true;
    }

    /// Return the cell width at (row, x) — helper to avoid borrow clash.
    fn i_cell_width(&self, row: usize, x: usize) -> u8 {
        self.buffer().cell_width(row, x)
    }

    // ------------------------------------------------------------------
    // Line flow (LF / IND / RI / NEL / scroll)
    // ------------------------------------------------------------------

    fn index(&mut self) {
        // xterm `index` / `lineFeed`: restrict, y++, then scroll only when the
        // new row is exactly scrollBottom+1; otherwise clamp to rows-1. Cursor
        // below the scroll region still advances. An explicit LF that lands on
        // an existing row clears that row's wrap flag.
        self.restrict_cursor();
        let b = self.buffer();
        let sb = b.scroll_bottom as i64;
        let rows = b.rows as i64;
        let top = b.scroll_top;
        let full = top == 0 && sb == rows - 1;
        let attr = Attr::erase_from(&b.cur_attr);
        let is_alt = b.is_alternate;
        let clear_wrap;
        {
            let b = self.buffer_mut();
            b.y += 1;
            if b.y == sb + 1 {
                b.y -= 1;
                if full && !is_alt {
                    b.scroll_up(&attr);
                } else {
                    b.scroll_region_up(top, sb as usize, &attr);
                }
                clear_wrap = false;
            } else if b.y >= rows {
                b.y = rows - 1;
                clear_wrap = false;
            } else {
                clear_wrap = true;
            }
        }
        if clear_wrap {
            let row = self.buffer().cursor_row();
            self.buffer_mut().line_mut(row).is_wrapped = false;
        }
        self.restrict_cursor();
    }

    fn reverse_index(&mut self) {
        // xterm `reverseIndex`: restrict, scroll at scrollTop, else y--.
        self.restrict_cursor();
        let b = self.buffer();
        let top = b.scroll_top;
        let bottom = b.scroll_bottom;
        let y = b.y;
        if y == top as i64 {
            let attr = Attr::erase_from(&b.cur_attr);
            let full = top == 0 && bottom == b.rows - 1;
            if full && !b.is_alternate {
                self.buffer_mut().scroll_down(&attr);
            } else {
                self.buffer_mut().scroll_region_down(top, bottom, &attr);
            }
        } else {
            self.buffer_mut().y = y - 1;
            self.restrict_cursor();
        }
    }

    fn line_feed(&mut self) {
        // LF matches IND in xterm (no convertEol in our facade).
        self.index();
    }

    // ------------------------------------------------------------------
    // Cursor movement (xterm InputHandler._restrictCursor / _setCursor /
    // _moveCursor). Relative moves intentionally feed the absolute y into
    // `_setCursor`, which re-adds scrollTop under origin mode — that quirk
    // is load-bearing for GateState parity.
    // ------------------------------------------------------------------

    fn restrict_cursor(&mut self) {
        let max_col = self.buffer().cols.saturating_sub(1);
        self.restrict_cursor_max(max_col);
    }

    fn restrict_cursor_max(&mut self, max_col: usize) {
        let origin = self.model.origin;
        let b = self.buffer_mut();
        if b.x > max_col {
            b.x = max_col;
        }
        if origin {
            let top = b.scroll_top as i64;
            let bottom = b.scroll_bottom as i64;
            if b.y < top {
                b.y = top;
            }
            if b.y > bottom {
                b.y = bottom;
            }
        } else {
            let max_row = b.rows.saturating_sub(1) as i64;
            if b.y < 0 {
                b.y = 0;
            }
            if b.y > max_row {
                b.y = max_row;
            }
        }
    }

    /// xterm `_setCursor(x, y)`: when origin mode is on, `y` is treated as
    /// relative to `scrollTop` even if the caller passed an absolute row
    /// (which is what `_moveCursor` and CHA do).
    fn set_cursor(&mut self, x: i64, y: i64) {
        let origin = self.model.origin;
        let b = self.buffer_mut();
        b.x = x.max(0) as usize;
        if origin {
            b.y = b.scroll_top as i64 + y;
        } else {
            b.y = y;
        }
        self.restrict_cursor();
    }

    fn move_cursor(&mut self, dx: i64, dy: i64) {
        self.restrict_cursor();
        let b = self.buffer();
        let nx = b.x as i64 + dx;
        let ny = b.y + dy;
        self.set_cursor(nx, ny);
    }

    fn cursor_up(&mut self, n: usize) {
        let n = n.max(1) as i64;
        let b = self.buffer();
        let diff_to_top = b.y - b.scroll_top as i64;
        if diff_to_top >= 0 {
            self.move_cursor(0, -diff_to_top.min(n));
        } else {
            self.move_cursor(0, -n);
        }
    }
    fn cursor_down(&mut self, n: usize) {
        let n = n.max(1) as i64;
        let b = self.buffer();
        let diff_to_bottom = b.scroll_bottom as i64 - b.y;
        if diff_to_bottom >= 0 {
            self.move_cursor(0, diff_to_bottom.min(n));
        } else {
            self.move_cursor(0, n);
        }
    }
    fn cursor_forward(&mut self, n: usize) {
        self.move_cursor(n.max(1) as i64, 0);
    }
    fn cursor_backward(&mut self, n: usize) {
        self.move_cursor(-(n.max(1) as i64), 0);
    }
    fn cursor_next_line(&mut self, n: usize) {
        self.cursor_down(n);
        self.buffer_mut().x = 0;
    }
    fn cursor_prev_line(&mut self, n: usize) {
        self.cursor_up(n);
        self.buffer_mut().x = 0;
    }
    fn cursor_col(&mut self, col: usize) {
        // CHA / HPA: `_setCursor(col-1, absoluteY)` — origin quirk applies.
        let c = if col == 0 { 0 } else { col - 1 };
        let y = self.buffer().y;
        self.set_cursor(c as i64, y);
    }
    fn cursor_row(&mut self, row: usize) {
        // VPA: `_setCursor(absoluteX, row-1)` — origin quirk applies.
        let r = if row == 0 { 0 } else { row - 1 };
        let x = self.buffer().x as i64;
        self.set_cursor(x, r as i64);
    }
    fn canonical_xy(&mut self, row: usize, col: usize, _origin: bool) {
        // CUP / HVP: 1-based params become 0-based relative (or absolute when
        // origin is off) coordinates passed straight to `_setCursor`.
        let y = if row == 0 { 0 } else { row - 1 };
        let x = if col == 0 { 0 } else { col - 1 };
        self.set_cursor(x as i64, y as i64);
    }

    // ------------------------------------------------------------------
    // Editing
    // ------------------------------------------------------------------

    fn erase_in_display(&mut self, param: usize) {
        // xterm `eraseInDisplay` calls `_restrictCursor(cols)` — not the
        // default `cols-1` — so a wrap-pending cursor (x == cols) is kept and
        // ED0 does not erase the last column of the current row.
        let cols = self.buffer().cols;
        self.restrict_cursor_max(cols);
        let b = self.buffer();
        let cr = b.cursor_row();
        let y = b.y as usize;
        let ybase = b.ybase as usize;
        let rows = b.rows;
        let x = b.x;
        let attr = Attr::erase_from(&b.cur_attr);
        match param {
            0 => {
                self.buffer_mut().erase_range(cr, x, cols, &attr);
                if x == 0 {
                    self.buffer_mut().line_mut(cr).is_wrapped = false;
                }
                for r in (y + 1)..rows {
                    let line = self.buffer_mut().line_mut(ybase + r);
                    line.blank_with(&attr);
                    line.is_wrapped = false;
                }
            }
            1 => {
                // xterm: erase [0, x+1) on the cursor row, clear wrap, and if
                // the erase reached the last column clear wrap on the next
                // viewport row (guarded — xterm throws when y is the last row).
                self.buffer_mut().erase_range(cr, 0, x + 1, &attr);
                self.buffer_mut().line_mut(cr).is_wrapped = false;
                if x + 1 >= cols && y + 1 < rows {
                    if let Some(line) = self.buffer_mut().lines.get_mut(cr + 1) {
                        line.is_wrapped = false;
                    }
                }
                // Reset viewport rows above the cursor (relative indices).
                for r in (0..y).rev() {
                    let line = self.buffer_mut().line_mut(ybase + r);
                    line.blank_with(&attr);
                    line.is_wrapped = false;
                }
            }
            2 | 3 => {
                for r in 0..rows {
                    let line = self.buffer_mut().line_mut(ybase + r);
                    line.blank_with(&attr);
                    line.is_wrapped = false;
                }
            }
            _ => {}
        }
    }

    fn erase_in_line(&mut self, param: usize) {
        // xterm `eraseInLine` also uses `_restrictCursor(cols)`.
        // clearWrap: EL0 only when erasing the whole line from col 0; EL2 always;
        // EL1 never. Continuation rows keep their isWrapped flag (xterm).
        let cols = self.buffer().cols;
        self.restrict_cursor_max(cols);
        let b = self.buffer();
        let cr = b.cursor_row();
        let x = b.x;
        let attr = Attr::erase_from(&b.cur_attr);
        match param {
            0 => {
                self.buffer_mut().erase_range(cr, x, cols, &attr);
                if x == 0 {
                    self.buffer_mut().line_mut(cr).is_wrapped = false;
                }
            }
            1 => self.buffer_mut().erase_range(cr, 0, x + 1, &attr),
            2 => {
                let line = self.buffer_mut().line_mut(cr);
                line.blank_with(&attr);
                line.is_wrapped = false;
            }
            _ => {}
        }
    }

    fn erase_chars(&mut self, count: usize) {
        // xterm ECH/ICH/DCH all start with `_restrictCursor()` (cols-1).
        self.restrict_cursor();
        let b = self.buffer();
        let (cr, x, cols) = (b.cursor_row(), b.x, b.cols);
        let end = (x + count).min(cols);
        let attr = Attr::erase_from(&b.cur_attr);
        self.buffer_mut().erase_range(cr, x, end, &attr);
    }

    fn insert_char(&mut self, count: usize) {
        self.restrict_cursor();
        let b = self.buffer();
        let (cr, x, cols) = (b.cursor_row(), b.x, b.cols);
        let attr = Attr::erase_from(&b.cur_attr);
        let shift = count.min(cols.saturating_sub(x));
        if shift == 0 {
            return;
        }
        self.buffer_mut().insert_cells(cr, x, shift, &attr);
    }

    fn delete_char(&mut self, count: usize) {
        self.restrict_cursor();
        let b = self.buffer();
        let (cr, x, cols) = (b.cursor_row(), b.x, b.cols);
        let attr = Attr::erase_from(&b.cur_attr);
        let shift = count.min(cols.saturating_sub(x));
        if shift == 0 {
            return;
        }
        // Mirror xterm `BufferLine.deleteCells`: shift left, fill the tail
        // with the erase attr, then repair wide-char halves at the seam.
        {
            let line = self.buffer_mut().line_mut(cr);
            if shift < cols.saturating_sub(x) {
                for col in x..(cols - shift) {
                    line.cells[col] = line.cells[col + shift].clone();
                }
                for col in (cols - shift)..cols {
                    line.cells[col].clear();
                    line.cells[col].set_attrs(&attr);
                }
            } else {
                for col in x..cols {
                    line.cells[col].clear();
                    line.cells[col].set_attrs(&attr);
                }
            }
        }
        let b = self.buffer_mut();
        if x > 0 && b.cell_width(cr, x - 1) == 2 {
            b.set_cell(cr, x - 1, 0, 1, &attr);
        }
        if x < cols && b.cell_width(cr, x) == 0 && !b.cell_has_content(cr, x) {
            b.set_cell(cr, x, 0, 1, &attr);
        }
    }

    fn insert_lines(&mut self, count: usize) {
        // xterm IL/DL: `_restrictCursor()` first (even when the cursor is
        // outside the scroll region and the edit becomes a no-op).
        self.restrict_cursor();
        let b = self.buffer();
        let top = b.scroll_top;
        let bottom = b.scroll_bottom;
        let y = b.y.max(0) as usize;
        if y < top || y > bottom {
            return;
        }
        let attr = Attr::erase_from(&b.cur_attr);
        self.buffer_mut()
            .insert_lines(top, bottom, y, count, &attr);
        // xterm IL/DL move the cursor to column 0.
        self.buffer_mut().x = 0;
    }

    fn delete_lines(&mut self, count: usize) {
        self.restrict_cursor();
        let b = self.buffer();
        let top = b.scroll_top;
        let bottom = b.scroll_bottom;
        let y = b.y.max(0) as usize;
        if y < top || y > bottom {
            return;
        }
        let attr = Attr::erase_from(&b.cur_attr);
        self.buffer_mut()
            .delete_lines(top, bottom, y, count, &attr);
        // xterm IL/DL move the cursor to column 0.
        self.buffer_mut().x = 0;
    }

    fn scroll_up_lines(&mut self, count: usize) {
        // CSI S (scroll up): xterm fills the new bottom line with eraseAttr (BCE).
        let b = self.buffer();
        let (top, bottom) = (b.scroll_top, b.scroll_bottom);
        let attr = Attr::erase_from(&b.cur_attr);
        for _ in 0..count {
            self.buffer_mut()
                .scroll_region_up(top, bottom, &attr);
        }
    }

    fn scroll_down_lines(&mut self, count: usize) {
        // CSI T (scroll down): xterm fills the new top line with nullCell
        // (default attributes), not eraseAttr — asymmetric with CSI S.
        let b = self.buffer();
        let (top, bottom) = (b.scroll_top, b.scroll_bottom);
        let attr = Attr::default();
        for _ in 0..count {
            self.buffer_mut()
                .scroll_region_down(top, bottom, &attr);
        }
    }

    fn set_margins(&mut self, top: usize, bottom: usize) {
        let rows = self.buffer().rows;
        let t = top.saturating_sub(1).min(rows - 1);
        let bt = if bottom == 0 || bottom > rows {
            rows - 1
        } else {
            bottom.saturating_sub(1)
        };
        if t >= bt {
            return;
        }
        {
            let b = self.buffer_mut();
            b.scroll_top = t;
            b.scroll_bottom = bt;
        }
        // xterm DECSTBM: `_setCursor(0, 0)` (origin-aware).
        self.set_cursor(0, 0);
    }

    // ------------------------------------------------------------------
    // SGR
    // ------------------------------------------------------------------

    fn set_attributes(&mut self, params: &[u16]) {
        if params.is_empty() {
            self.buffer_mut().cur_attr = Attr::default();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            let p = params[i] as usize;
            match p {
                0 => self.buffer_mut().cur_attr = Attr::default(),
                1 => self.buffer_mut().cur_attr.flags |= FLAG_BOLD,
                2 => self.buffer_mut().cur_attr.flags |= FLAG_DIM,
                3 => self.buffer_mut().cur_attr.flags |= FLAG_ITALIC,
                4 => self.buffer_mut().cur_attr.flags |= FLAG_UNDERLINE,
                5 => self.buffer_mut().cur_attr.flags |= FLAG_BLINK,
                7 => self.buffer_mut().cur_attr.flags |= FLAG_INVERSE,
                8 => self.buffer_mut().cur_attr.flags |= FLAG_INVISIBLE,
                9 => self.buffer_mut().cur_attr.flags |= FLAG_STRUCK,
                21 => self.buffer_mut().cur_attr.flags |= FLAG_OVERLINE,
                22 => {
                    self.buffer_mut().cur_attr.flags &= !(FLAG_BOLD | FLAG_DIM);
                }
                23 => self.buffer_mut().cur_attr.flags &= !FLAG_ITALIC,
                24 => self.buffer_mut().cur_attr.flags &= !FLAG_UNDERLINE,
                25 => self.buffer_mut().cur_attr.flags &= !FLAG_BLINK,
                27 => self.buffer_mut().cur_attr.flags &= !FLAG_INVERSE,
                28 => self.buffer_mut().cur_attr.flags &= !FLAG_INVISIBLE,
                29 => self.buffer_mut().cur_attr.flags &= !FLAG_STRUCK,
                30..=37 => {
                    let a = self.buffer_mut();
                    a.cur_attr.fg = (p - 30) as i32;
                    a.cur_attr.fg_mode = COLOR_MODE_P16;
                }
                38 => {
                    let (adv, mode, args) = self.read_color(params, i);
                    self.apply_color(true, mode, &args);
                    // `adv` already counts this parameter; skip the loop's trailing +1.
                    i += adv;
                    continue;
                }
                39 => {
                    let a = self.buffer_mut();
                    a.cur_attr.fg = -1;
                    a.cur_attr.fg_mode = COLOR_MODE_DEFAULT;
                }
                40..=47 => {
                    let a = self.buffer_mut();
                    a.cur_attr.bg = (p - 40) as i32;
                    a.cur_attr.bg_mode = COLOR_MODE_P16;
                }
                48 => {
                    let (adv, mode, args) = self.read_color(params, i);
                    self.apply_color(false, mode, &args);
                    // `adv` already counts this parameter; skip the loop's trailing +1.
                    i += adv;
                    continue;
                }
                49 => {
                    let a = self.buffer_mut();
                    a.cur_attr.bg = -1;
                    a.cur_attr.bg_mode = COLOR_MODE_DEFAULT;
                }
                53 => self.buffer_mut().cur_attr.flags |= FLAG_OVERLINE,
                55 => self.buffer_mut().cur_attr.flags &= !FLAG_OVERLINE,
                90..=97 => {
                    let a = self.buffer_mut();
                    a.cur_attr.fg = (p - 90 + 8) as i32;
                    a.cur_attr.fg_mode = COLOR_MODE_P16;
                }
                100..=107 => {
                    let a = self.buffer_mut();
                    a.cur_attr.bg = (p - 100 + 8) as i32;
                    a.cur_attr.bg_mode = COLOR_MODE_P16;
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn read_color(&self, params: &[u16], i: usize) -> (usize, usize, Vec<u16>) {
        let mode = params.get(i + 1).copied().unwrap_or(0) as usize;
        match mode {
            5 => {
                let v = params.get(i + 2).copied().unwrap_or(0);
                (3, 5, vec![v])
            }
            2 => {
                let r = params.get(i + 2).copied().unwrap_or(0);
                let g = params.get(i + 3).copied().unwrap_or(0);
                let b = params.get(i + 4).copied().unwrap_or(0);
                (5, 2, vec![r, g, b])
            }
            _ => (1, mode, vec![]),
        }
    }

    fn apply_color(&mut self, fg: bool, mode: usize, args: &[u16]) {
        let a = self.buffer_mut();
        if fg {
            match mode {
                5 => {
                    a.cur_attr.fg = (args.first().copied().unwrap_or(0) & 0xff) as i32;
                    a.cur_attr.fg_mode = COLOR_MODE_P256;
                }
                2 => {
                    let r = args.first().copied().unwrap_or(0) as i32;
                    let g = args.get(1).copied().unwrap_or(0) as i32;
                    let b = args.get(2).copied().unwrap_or(0) as i32;
                    a.cur_attr.fg = (r << 16) | (g << 8) | b;
                    a.cur_attr.fg_mode = COLOR_MODE_RGB;
                }
                _ => {}
            }
        } else {
            match mode {
                5 => {
                    a.cur_attr.bg = (args.first().copied().unwrap_or(0) & 0xff) as i32;
                    a.cur_attr.bg_mode = COLOR_MODE_P256;
                }
                2 => {
                    let r = args.first().copied().unwrap_or(0) as i32;
                    let g = args.get(1).copied().unwrap_or(0) as i32;
                    let b = args.get(2).copied().unwrap_or(0) as i32;
                    a.cur_attr.bg = (r << 16) | (g << 8) | b;
                    a.cur_attr.bg_mode = COLOR_MODE_RGB;
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------
    // Modes and save/restore
    // ------------------------------------------------------------------

    fn saved_slot(&self) -> Option<SavedCursor> {
        if self.model.active_alt {
            self.saved_alt.clone()
        } else {
            self.saved_normal.clone()
        }
    }
    fn save_cursor(&mut self) {
        // xterm InputHandler.saveCursor: x, absolute y, fg/bg (and charset).
        // Origin, margins and cursor visibility are intentionally not saved.
        let b = self.buffer();
        let saved = SavedCursor {
            x: b.x as i64,
            y: b.ybase + b.y,
            attr: b.cur_attr.clone(),
        };
        if self.model.active_alt {
            self.saved_alt = Some(saved);
        } else {
            self.saved_normal = Some(saved);
        }
    }
    fn restore_cursor(&mut self) {
        // xterm Buffer always has savedX/savedY (default 0). DECRC with no
        // prior DECSC therefore restores to (0, 0) relative to ybase, then
        // `_restrictCursor` clamps — under origin mode that means scrollTop,
        // not the absolute top of the viewport. Margins/origin/visibility
        // are intentionally left alone.
        if let Some(s) = self.saved_slot() {
            let b = self.buffer_mut();
            b.x = s.x.max(0) as usize;
            b.y = (s.y - b.ybase).max(0);
            b.cur_attr = s.attr.clone();
        } else {
            let b = self.buffer_mut();
            b.x = 0;
            b.y = 0;
            b.cur_attr = Attr::default();
        }
        self.restrict_cursor();
    }

    fn set_private_mode(&mut self, params: &[u16], set: bool) {
        for &p in params {
            let p = p as usize;
            match p {
                1 => self.model.application_cursor_keys = set,
                3 => {}
                4 => self.model.insert = set,
                5 => {}
                6 => {
                    self.model.origin = set;
                    let b = self.buffer_mut();
                    b.x = 0;
                    b.y = if set { b.scroll_top as i64 } else { 0 };
                }
                7 => self.model.wrap = set,
                9 | 1000 => {
                    self.model.mouse_tracking = if set {
                        "x10".to_string()
                    } else {
                        "none".to_string()
                    };
                }
                1002 => {
                    self.model.mouse_tracking = if set {
                        "drag".to_string()
                    } else {
                        "none".to_string()
                    };
                }
                1003 => {
                    self.model.mouse_tracking = if set {
                        "any".to_string()
                    } else {
                        "none".to_string()
                    };
                }
                25 => {
                    self.cursor_visible = set;
                    self.observed_cursor_visible = set;
                }
                45 => self.model.reverse_wraparound = set,
                66 => self.model.application_keypad = set,
                1004 => self.model.send_focus = set,
                2004 => self.model.bracketed_paste = set,
                2026 => self.model.synchronized_output = set,
                1048 | 47 | 1047 | 1049 => {
                    let alt_switch = p == 47 || p == 1047 || p == 1049;
                    if set {
                        self.save_cursor();
                        if alt_switch {
                            self.activate_alt();
                        }
                    } else if p == 1049 {
                        // 1049 decrement: return to primary and restore the
                        // cursor saved when the alternate buffer was entered.
                        self.deactivate_alt();
                        self.restore_cursor();
                    } else if alt_switch {
                        self.deactivate_alt();
                    } else {
                        self.restore_cursor();
                    }
                }
                _ => {}
            }
        }
    }

    fn set_ansi_mode(&mut self, params: &[u16], set: bool) {
        for &p in params {
            if p as usize == 4 {
                self.model.insert = set;
            }
        }
    }

    fn activate_alt(&mut self) {
        // xterm BufferSet.activateAltBuffer: switching FROM normal fills/clears
        // alt and copies the normal cursor. Re-asserting 1049h/47h/1047h while
        // already on alt is a no-op (alt keeps its content and margins).
        // SGR (`_curAttrData`) is global in xterm — carry it onto the alt buffer.
        if self.model.active_alt {
            return;
        }
        let nx = self.model.normal.x;
        let ny = self.model.normal.y;
        let sgr = self.model.normal.cur_attr.clone();
        // xterm `_eraseAttrData`: keep default fg/flags, carry current bg (BCE).
        let mut erase = Attr::default();
        erase.bg = sgr.bg;
        erase.bg_mode = sgr.bg_mode;
        self.model.active_alt = true;
        let b = self.buffer_mut();
        let cols = b.cols;
        let rows = b.rows;
        b.lines.clear();
        for _ in 0..rows {
            let mut line = Line::new(cols);
            line.blank_with(&erase);
            b.lines.push(line);
        }
        b.ybase = 0;
        b.x = nx;
        b.y = ny;
        b.scroll_top = 0;
        b.scroll_bottom = rows.saturating_sub(1);
        b.cur_attr = sgr;
    }
    fn deactivate_alt(&mut self) {
        // xterm BufferSet.activateNormalBuffer: copy alt cursor onto normal,
        // clear alt, switch. Each buffer keeps its own scroll margins; origin
        // mode is global and untouched. 1049l then calls restore_cursor().
        // Carry the global SGR onto the normal buffer.
        if !self.model.active_alt {
            return;
        }
        let ax = self.model.alternate.x;
        let ay = self.model.alternate.y;
        let sgr = self.model.alternate.cur_attr.clone();
        self.model.active_alt = false;
        {
            let b = self.buffer_mut();
            b.x = ax;
            b.y = ay;
            b.cur_attr = sgr;
        }
        // Free alt content like xterm's clear().
        let cols = self.model.alternate.cols;
        let rows = self.model.alternate.rows;
        self.model.alternate.lines.clear();
        for _ in 0..rows {
            self.model.alternate.lines.push(Line::new(cols));
        }
        self.model.alternate.ybase = 0;
        self.model.alternate.x = 0;
        self.model.alternate.y = 0;
        self.model.alternate.scroll_top = 0;
        self.model.alternate.scroll_bottom = rows.saturating_sub(1);
    }

    // ------------------------------------------------------------------
    // Queries
    // ------------------------------------------------------------------

    fn device_attributes(&mut self) {
        self.replies.push(Reply::text("\x1b[?1;2c"));
    }
    fn device_attributes_secondary(&mut self) {
        self.replies.push(Reply::text("\x1b[>0;276;0c"));
    }
    fn device_status_report(&mut self) {
        self.replies.push(Reply::text("\x1b[0n"));
    }
    fn cursor_position_report(&mut self) {
        let b = self.buffer();
        // CPR is 1-based within the viewport (not including scrollback).
        let row = b.y.max(0) as i64 + 1;
        let col = b.x as i64 + 1;
        self.replies
            .push(Reply::text(&format!("\x1b[{};{}R", row, col)));
    }

    // ------------------------------------------------------------------
    // Tab stops
    // ------------------------------------------------------------------

    fn tab(&mut self) {
        let b = self.buffer();
        let cols = b.cols;
        let x = b.x;
        let mut nx = x + 1;
        while nx < cols && !b.tabs.get(nx).copied().unwrap_or(false) {
            nx += 1;
        }
        self.buffer_mut().x = nx.min(cols - 1);
    }
    fn tab_clear(&mut self, param: usize) {
        match param {
            0 => {
                let x = self.buffer().x;
                if let Some(t) = self.buffer_mut().tabs.get_mut(x) {
                    *t = false;
                }
            }
            3 => {
                for t in self.buffer_mut().tabs.iter_mut() {
                    *t = false;
                }
            }
            _ => {}
        }
    }
    fn tab_set(&mut self) {
        let x = self.buffer().x;
        if let Some(t) = self.buffer_mut().tabs.get_mut(x) {
            *t = true;
        }
    }

    // ------------------------------------------------------------------
    // Reset
    // ------------------------------------------------------------------

    fn reset(&mut self) {
        let cols = self.model.cols as u16;
        let rows = self.model.rows as u16;
        self.model = ScreenModel::new(cols, rows);
        self.cursor_visible = true;
        self.observed_cursor_visible = true;
        self.observed_scroll_top = 0;
        self.observed_scroll_bottom = rows.max(1).saturating_sub(1) as usize;
        self.grapheme_normal = 0;
        self.grapheme_alt = 0;
        self.saved_normal = None;
        self.saved_alt = None;
    }
}

impl vte::Perform for Engine {
    fn print(&mut self, c: char) {
        self.print_codepoint(c as u32);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                // xterm backspace: without reverse-wrap, `_restrictCursor()` first
                // (clamping the wrap-pending x==cols down to cols-1) then x--.
                if !self.model.reverse_wraparound {
                    self.restrict_cursor();
                    if self.buffer().x > 0 {
                        self.buffer_mut().x -= 1;
                    }
                } else {
                    // Reverse-wrap allows x==cols so the last cell is addressable.
                    let cols = self.model.cols;
                    {
                        let b = self.buffer_mut();
                        if b.x > cols {
                            b.x = cols;
                        }
                    }
                    self.restrict_cursor_max(cols);
                    if self.buffer().x > 0 {
                        self.buffer_mut().x -= 1;
                    } else {
                        let b = self.buffer();
                        let y = b.y;
                        let top = b.scroll_top as i64;
                        let bottom = b.scroll_bottom as i64;
                        let wrapped = {
                            let row = b.cursor_row();
                            b.line(row).is_wrapped
                        };
                        if y > top && y <= bottom && wrapped {
                            let row = self.buffer().cursor_row();
                            self.buffer_mut().line_mut(row).is_wrapped = false;
                            self.buffer_mut().y = y - 1;
                            self.buffer_mut().x = cols.saturating_sub(1);
                        }
                    }
                }
            }
            0x09 => self.tab(),
            0x0a | 0x0b | 0x0c => self.line_feed(),
            0x0d => self.buffer_mut().x = 0,
            _ => {}
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        let private = intermediates.contains(&b'?');
        let secondary = intermediates.contains(&b'>');
        let flat: Vec<u16> = params.iter().flatten().copied().collect();
        let first = flat.first().copied().unwrap_or(0) as usize;
        let n = if first == 0 { 1 } else { first };

        match action {
            '@' => self.insert_char(n),
            'A' => self.cursor_up(n),
            'B' => self.cursor_down(n),
            'C' => self.cursor_forward(n),
            'D' => self.cursor_backward(n),
            'E' => self.cursor_next_line(n),
            'F' => self.cursor_prev_line(n),
            'G' => self.cursor_col(first),
            'd' => self.cursor_row(first),
            'f' | 'H' => {
                let row = first;
                let col = flat.get(1).copied().unwrap_or(0) as usize;
                self.canonical_xy(row, col, self.model.origin);
            }
            'h' => {
                if private {
                    self.set_private_mode(&flat, true);
                } else {
                    self.set_ansi_mode(&flat, true);
                }
            }
            'l' => {
                if private {
                    self.set_private_mode(&flat, false);
                } else {
                    self.set_ansi_mode(&flat, false);
                }
            }
            'J' => self.erase_in_display(first),
            'K' => self.erase_in_line(first),
            'L' => self.insert_lines(n),
            'M' => self.delete_lines(n),
            'P' => self.delete_char(n),
            'S' => self.scroll_up_lines(n),
            'T' => self.scroll_down_lines(n),
            'X' => self.erase_chars(n),
            'c' => {
                if secondary {
                    self.device_attributes_secondary();
                } else {
                    self.device_attributes();
                }
            }
            'g' => self.tab_clear(first),
            'm' => self.set_attributes(&flat),
            'n' => match first {
                5 => self.device_status_report(),
                6 => self.cursor_position_report(),
                _ => {}
            },
            'r' => {
                if !private {
                    let top = first;
                    let bottom = flat.get(1).copied().unwrap_or(0) as usize;
                    self.set_margins(top, bottom);
                    // Observed margins mirror the oracle recorder's DECSTBM
                    // observer: raw paper coords with `|| 1` / `|| rows`
                    // defaults, evaluated against the raw params — not the
                    // engine's clamped region. Not updated on resize.
                    let rows = self.model.rows as usize;
                    let obs_top = (if top == 0 { 1 } else { top }).saturating_sub(1);
                    let obs_bottom = (if bottom == 0 { rows } else { bottom }).saturating_sub(1);
                    if obs_top < obs_bottom && obs_bottom < rows {
                        self.observed_scroll_top = obs_top;
                        self.observed_scroll_bottom = obs_bottom;
                    }
                }
            }
            'p' => {
                // Hard reset `CSI ! p` also resets the observer state.
                if intermediates.contains(&b'!') {
                    self.reset();
                }
            }
            's' => {
                if !private {
                    self.save_cursor();
                }
            }
            'u' => {
                if !private {
                    self.restore_cursor();
                }
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match byte {
            b'c' => self.reset(),
            b'D' => self.index(),
            b'E' => {
                self.index();
                self.buffer_mut().x = 0;
            }
            b'M' => self.reverse_index(),
            b'H' => self.tab_set(),
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'=' => self.model.application_keypad = true, // DECKPAM
            b'>' => self.model.application_keypad = false, // DECKPNM
            b'0' | b'B' => {
                // DEC charset designation: `\x1b(` then the chart set selector.
                if intermediates.contains(&b'(') {
                    self.g0_charset = if byte == b'0' { 2 } else { 0 };
                }
            }
            _ => {
                let _ = intermediates;
            }
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell: bool) {
        if params.is_empty() {
            return;
        }
        // vte may split on `;` (`["10","?"]`) or pass a single payload (`["10;?"]`).
        let joined = params
            .iter()
            .map(|p| String::from_utf8_lossy(p))
            .collect::<Vec<_>>()
            .join(";");
        if joined == "10;?" {
            self.replies.push(Reply::raw(OSC_10_ANSWER.as_bytes().to_vec()));
        } else if joined == "11;?" {
            self.replies.push(Reply::raw(OSC_11_ANSWER.as_bytes().to_vec()));
        }
    }
}