//! Character widths and join state, equivalent to xterm.js 6.0.0 `UnicodeV6` + `UnicodeService`.
use crate::width_table::NON_UNIT_WIDTHS;

/// xterm `wcwidth`: 0, 1 or 2 columns. Surrogates and unassigned code points are 1.
pub fn wcwidth(code: u32) -> u8 {
    match NON_UNIT_WIDTHS.binary_search_by(|&(lo, hi, _)| {
        if code < lo {
            std::cmp::Ordering::Greater
        } else if code > hi {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(index) => NON_UNIT_WIDTHS[index].2,
        Err(_) => 1,
    }
}

/// xterm `UnicodeCharProperties`: bit 0 = should join, bits 1..2 = width, rest = kind (always 0 here).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Props(pub u32);

impl Props {
    pub fn should_join(self) -> bool {
        self.0 & 1 != 0
    }
    pub fn width(self) -> u8 {
        ((self.0 >> 1) & 3) as u8
    }
    fn new(width: u8, join: bool) -> Self {
        Self((u32::from(width) & 3) << 1 | u32::from(join))
    }
    /// xterm `UnicodeV6.charProperties`.
    pub fn of(code: u32, preceding: Props) -> Self {
        let mut width = wcwidth(code);
        let mut join = width == 0 && preceding.0 != 0;
        if join {
            let old = preceding.width();
            if old == 0 {
                join = false;
            } else if old > width {
                width = old;
            }
        }
        Self::new(width, join)
    }
}
