//! Attribute model: fg/bg colors and cell flags, matching xterm.js 6.0.0
//! (`AttributeData`). The replay gate compares these values exactly, so the
//! stored numbers mirror xterm's own.

/// Color-mode numbers reported by `getFgColorMode` / `getBgColorMode`.
pub const COLOR_MODE_DEFAULT: u32 = 0;
pub const COLOR_MODE_P16: u32 = 1 << 24;
pub const COLOR_MODE_P256: u32 = 1 << 25;
pub const COLOR_MODE_RGB: u32 = 3 * 16_777_216;

/// Cell attribute flags (bit positions of `cell.isBold()` etc).
pub const FLAG_BOLD: u16 = 1 << 0;
pub const FLAG_ITALIC: u16 = 1 << 1;
pub const FLAG_DIM: u16 = 1 << 2;
pub const FLAG_UNDERLINE: u16 = 1 << 3;
pub const FLAG_BLINK: u16 = 1 << 4;
pub const FLAG_INVERSE: u16 = 1 << 5;
pub const FLAG_INVISIBLE: u16 = 1 << 6;
pub const FLAG_STRUCK: u16 = 1 << 7;
pub const FLAG_OVERLINE: u16 = 1 << 8;

/// The current drawing attribute (SGR state).
#[derive(Clone, Debug)]
pub struct Attr {
    pub fg: i32,
    pub fg_mode: u32,
    pub bg: i32,
    pub bg_mode: u32,
    pub flags: u16,
}

impl Default for Attr {
    fn default() -> Self {
        Self {
            fg: -1,
            fg_mode: COLOR_MODE_DEFAULT,
            bg: -1,
            bg_mode: COLOR_MODE_DEFAULT,
            flags: 0,
        }
    }
}

impl Attr {
    pub fn is_default(&self) -> bool {
        self.fg == -1
            && self.fg_mode == COLOR_MODE_DEFAULT
            && self.bg == -1
            && self.bg_mode == COLOR_MODE_DEFAULT
            && self.flags == 0
    }

    /// xterm BCE erase/fill cell: keep only the current background; fg and
    /// flags reset to defaults (`InputHandler._updateEraseAttr`).
    pub fn erase_from(cur: &Attr) -> Attr {
        Attr {
            fg: -1,
            fg_mode: COLOR_MODE_DEFAULT,
            bg: cur.bg,
            bg_mode: cur.bg_mode,
            flags: 0,
        }
    }
}