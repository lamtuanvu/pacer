//! An xterm-compatible terminal screen model for Pacer sessions (ADR 0032).
//!
//! The behaviour follows xterm.js 6.0.0 (MIT), the engine the TypeScript core uses, and is held to it by
//! `scripts/replay-gate`. Gaps against xterm.js are listed in the crate README section of ADR 0032.
mod buffer;
mod cell;
mod parser;
mod serialize;
mod term;
mod width;
mod width_table;

pub use buffer::Buffer;
pub use cell::{
    Attr, BG_DIM, BG_ITALIC, BG_OVERLINE, Cell, FG_BLINK, FG_BOLD, FG_INVERSE, FG_INVISIBLE,
    FG_STRIKETHROUGH, Line,
};
pub use term::{Charset, MAX_COLS, MAX_ROWS, MAX_SCROLLBACK, Modes, MouseTracking, Screen};
pub use width::{Props, wcwidth};
