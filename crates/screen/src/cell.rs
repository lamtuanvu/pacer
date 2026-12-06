//! Cells, pens and lines, ported from xterm.js 6.0.0 `BufferLine`/`AttributeData` (MIT).

pub const CM_MASK: u32 = 0x300_0000;
pub const CM_P16: u32 = 0x100_0000;
pub const CM_P256: u32 = 0x200_0000;
pub const CM_RGB: u32 = 0x300_0000;
pub const PCOLOR_MASK: u32 = 0xFF;
pub const RGB_MASK: u32 = 0xFF_FFFF;

pub const FG_INVERSE: u32 = 0x400_0000;
pub const FG_BOLD: u32 = 0x800_0000;
pub const FG_UNDERLINE: u32 = 0x1000_0000;
pub const FG_BLINK: u32 = 0x2000_0000;
pub const FG_INVISIBLE: u32 = 0x4000_0000;
pub const FG_STRIKETHROUGH: u32 = 0x8000_0000;

pub const BG_ITALIC: u32 = 0x400_0000;
pub const BG_DIM: u32 = 0x800_0000;
pub const BG_HAS_EXTENDED: u32 = 0x1000_0000;
pub const BG_PROTECTED: u32 = 0x2000_0000;
pub const BG_OVERLINE: u32 = 0x4000_0000;

/// A pen: foreground/background words with the xterm bit layout plus the underline style that
/// lives in xterm's extended attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    pub fg: u32,
    pub bg: u32,
    /// Underline style (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed). Only meaningful when
    /// `BG_HAS_EXTENDED` is set, like xterm's `extended` object.
    pub underline_style: u8,
}

impl Attr {
    pub fn is_default(&self) -> bool {
        self.fg == 0 && self.bg == 0
    }
    pub fn is_underline(&self) -> bool {
        if self.bg & BG_HAS_EXTENDED != 0 && self.underline_style != 0 {
            return true;
        }
        self.fg & FG_UNDERLINE != 0
    }
    pub fn fg_mode(&self) -> u32 {
        self.fg & CM_MASK
    }
    pub fn bg_mode(&self) -> u32 {
        self.bg & CM_MASK
    }
    pub fn fg_color(&self) -> i64 {
        color(self.fg)
    }
    pub fn bg_color(&self) -> i64 {
        color(self.bg)
    }
    /// xterm `updateExtended`: the flag follows whether an extended attribute is in use.
    pub fn update_extended(&mut self) {
        if self.underline_style == 0 {
            self.bg &= !BG_HAS_EXTENDED;
        } else {
            self.bg |= BG_HAS_EXTENDED;
        }
    }
}

fn color(word: u32) -> i64 {
    match word & CM_MASK {
        CM_P16 | CM_P256 => i64::from(word & PCOLOR_MASK),
        CM_RGB => i64::from(word & RGB_MASK),
        _ => -1,
    }
}

/// One terminal cell. `width` is 0 for the placeholder after a wide character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Code point; 0 for an empty cell.
    pub ch: u32,
    /// Base character plus combining characters, when more than one code point shares the cell.
    pub combined: Option<Box<str>>,
    pub width: u8,
    pub attr: Attr,
}

impl Cell {
    pub fn null(attr: Attr) -> Self {
        Self {
            ch: 0,
            combined: None,
            width: 1,
            attr: normalize(attr),
        }
    }
    pub fn from_codepoint(ch: u32, width: u8, attr: Attr) -> Self {
        Self {
            ch,
            combined: None,
            width,
            attr: normalize(attr),
        }
    }
    pub fn has_content(&self) -> bool {
        self.ch != 0 || self.combined.is_some()
    }
    /// xterm `getChars()`.
    pub fn chars(&self) -> String {
        if let Some(text) = &self.combined {
            return text.to_string();
        }
        if self.ch != 0 {
            return char::from_u32(self.ch)
                .map(String::from)
                .unwrap_or_default();
        }
        String::new()
    }
}

/// xterm only keeps extended attributes while the bit is set.
fn normalize(mut attr: Attr) -> Attr {
    if attr.bg & BG_HAS_EXTENDED == 0 {
        attr.underline_style = 0;
    }
    attr
}

#[derive(Clone, Debug)]
pub struct Line {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

impl Line {
    pub fn new(cols: usize, fill: &Cell, wrapped: bool) -> Self {
        Self {
            cells: vec![fill.clone(); cols],
            wrapped,
        }
    }
    pub fn len(&self) -> usize {
        self.cells.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
    pub fn width(&self, index: usize) -> u8 {
        self.cells.get(index).map_or(0, |cell| cell.width)
    }
    pub fn has_width(&self, index: usize) -> bool {
        self.width(index) != 0
    }
    pub fn has_content(&self, index: usize) -> bool {
        self.cells.get(index).is_some_and(Cell::has_content)
    }
    pub fn is_protected(&self, index: usize) -> bool {
        self.cells
            .get(index)
            .is_some_and(|cell| cell.attr.bg & BG_PROTECTED != 0)
    }
    pub fn set_cell(&mut self, index: usize, cell: &Cell) {
        if let Some(slot) = self.cells.get_mut(index) {
            *slot = cell.clone();
        }
    }
    pub fn set_cell_from_codepoint(&mut self, index: usize, ch: u32, width: u8, attr: Attr) {
        if let Some(slot) = self.cells.get_mut(index) {
            *slot = Cell::from_codepoint(ch, width, attr);
        }
    }
    /// xterm `addCodepointToCell`.
    pub fn add_codepoint_to_cell(&mut self, index: usize, ch: u32, width: u8) {
        let Some(cell) = self.cells.get_mut(index) else {
            return;
        };
        let added = char::from_u32(ch).unwrap_or('\u{fffd}');
        if let Some(text) = &cell.combined {
            let mut next = text.to_string();
            next.push(added);
            cell.combined = Some(next.into_boxed_str());
        } else if cell.ch != 0 {
            let mut text = char::from_u32(cell.ch)
                .map(String::from)
                .unwrap_or_default();
            text.push(added);
            cell.combined = Some(text.into_boxed_str());
            cell.ch = 0;
        } else {
            cell.ch = ch;
            cell.width = 1;
        }
        if width != 0 {
            cell.width = width;
        }
    }
    pub fn get_string(&self, index: usize) -> String {
        self.cells.get(index).map(Cell::chars).unwrap_or_default()
    }
    pub fn insert_cells(&mut self, pos: usize, n: usize, fill: &Cell) {
        let len = self.len();
        if len == 0 {
            return;
        }
        let pos = pos % len;
        if pos > 0 && self.width(pos - 1) == 2 {
            self.set_cell_from_codepoint(pos - 1, 0, 1, fill.attr);
        }
        if n < len - pos {
            for i in (0..len - pos - n).rev() {
                let moved = self.cells[pos + i].clone();
                self.cells[pos + n + i] = moved;
            }
            for i in 0..n {
                self.cells[pos + i] = fill.clone();
            }
        } else {
            for i in pos..len {
                self.cells[i] = fill.clone();
            }
        }
        if self.width(len - 1) == 2 {
            self.set_cell_from_codepoint(len - 1, 0, 1, fill.attr);
        }
    }
    pub fn delete_cells(&mut self, pos: usize, n: usize, fill: &Cell) {
        let len = self.len();
        if len == 0 {
            return;
        }
        let pos = pos % len;
        if n < len - pos {
            for i in 0..len - pos - n {
                let moved = self.cells[pos + n + i].clone();
                self.cells[pos + i] = moved;
            }
            for i in len - n..len {
                self.cells[i] = fill.clone();
            }
        } else {
            for i in pos..len {
                self.cells[i] = fill.clone();
            }
        }
        if pos > 0 && self.width(pos - 1) == 2 {
            self.set_cell_from_codepoint(pos - 1, 0, 1, fill.attr);
        }
        if self.width(pos) == 0 && !self.has_content(pos) {
            self.set_cell_from_codepoint(pos, 0, 1, fill.attr);
        }
    }
    pub fn replace_cells(&mut self, start: usize, end: usize, fill: &Cell, respect_protect: bool) {
        let len = self.len();
        let (mut start, end) = (start, end);
        if respect_protect {
            if start > 0 && self.width(start - 1) == 2 && !self.is_protected(start - 1) {
                self.set_cell_from_codepoint(start - 1, 0, 1, fill.attr);
            }
            if end < len && end > 0 && self.width(end - 1) == 2 && !self.is_protected(end) {
                self.set_cell_from_codepoint(end, 0, 1, fill.attr);
            }
            while start < end && start < len {
                if !self.is_protected(start) {
                    self.set_cell(start, fill);
                }
                start += 1;
            }
            return;
        }
        if start > 0 && self.width(start - 1) == 2 {
            self.set_cell_from_codepoint(start - 1, 0, 1, fill.attr);
        }
        if end < len && end > 0 && self.width(end - 1) == 2 {
            self.set_cell_from_codepoint(end, 0, 1, fill.attr);
        }
        while start < end && start < len {
            self.set_cell(start, fill);
            start += 1;
        }
    }
    pub fn resize(&mut self, cols: usize, fill: &Cell) {
        self.cells.resize(cols, fill.clone());
    }
    pub fn fill(&mut self, fill: &Cell, respect_protect: bool) {
        for index in 0..self.len() {
            if !respect_protect || !self.is_protected(index) {
                self.cells[index] = fill.clone();
            }
        }
    }
    pub fn trimmed_length(&self) -> usize {
        for index in (0..self.len()).rev() {
            if self.cells[index].has_content() {
                return index + usize::from(self.cells[index].width);
            }
        }
        0
    }
    /// xterm `copyCellsFrom`; `source` is a snapshot because lines of one wrapped group are edited together.
    pub fn copy_cells_from(
        &mut self,
        source: &Line,
        src_col: usize,
        dest_col: usize,
        length: usize,
        reverse: bool,
    ) {
        let mut copy = |cell: usize| {
            if let (Some(from), Some(slot)) = (
                source.cells.get(src_col + cell),
                self.cells.get_mut(dest_col + cell),
            ) {
                *slot = from.clone();
            }
        };
        if reverse {
            for cell in (0..length).rev() {
                copy(cell);
            }
        } else {
            for cell in 0..length {
                copy(cell);
            }
        }
    }
    /// xterm `translateToString`.
    pub fn translate_to_string(
        &self,
        trim_right: bool,
        start: usize,
        end: Option<usize>,
    ) -> String {
        let mut end = end.unwrap_or(self.len());
        if trim_right {
            end = end.min(self.trimmed_length());
        }
        let mut start = start;
        let mut out = String::new();
        while start < end {
            let Some(cell) = self.cells.get(start) else {
                break;
            };
            if cell.has_content() {
                out.push_str(&cell.chars());
            } else {
                out.push(' ');
            }
            start += usize::from(cell.width).max(1);
        }
        out
    }
}
