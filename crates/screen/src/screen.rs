//! Native terminal screen implementation: an in-tree emulator layer that
//! matches the TypeScript `Screen` on the schema-2 replay gate.
//!
//! The engine is a faithful port of xterm.js 6.0.0's terminal internals
//! (see `crate::engine::input::Engine`), adding:
//! - xterm.js 6 UnicodeV6 width table (via `width.rs`)
//! - Query reply handling (DA1, DA2, DSR, CPR, OSC 10/11)
//! - Scroll region, cursor visibility, insert/origin/autowrap modes
//! - Checkpoint ANSI export and restore
//! - Plain text extraction (cursor row or viewport)

use crate::{Reply, ScreenCheckpoint};
use crate::engine::input::Engine as InnerEngine;

/// The native terminal screen facade.
pub struct Screen {
    engine: InnerEngine,
}

impl Screen {
    /// Create a new screen with the given dimensions.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            engine: InnerEngine::new(cols, rows),
        }
    }

    /// Process output bytes and return query replies.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<Reply> {
        self.engine.output(bytes)
    }

    /// Resize the screen to new dimensions.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.engine.resize(cols as usize, rows as usize);
    }

    /// Get the number of columns.
    pub fn cols(&self) -> u16 {
        self.engine.cols()
    }

    /// Get the number of rows.
    pub fn rows(&self) -> u16 {
        self.engine.rows()
    }

    /// Create a checkpoint of the current screen state.
    pub fn checkpoint(&self) -> ScreenCheckpoint {
        ScreenCheckpoint {
            cols: self.engine.cols(),
            rows: self.engine.rows(),
            screen_ansi: self.engine.checkpoint_ansi(),
        }
    }

    /// Restore the screen from a checkpoint.
    pub fn restore(&mut self, cols: u16, rows: u16, ansi: &[u8]) {
        self.engine.restore(cols, rows, ansi);
    }

    /// Get plain text representation.
    pub fn plain(&self, through_viewport: bool) -> String {
        self.engine.plain(through_viewport)
    }

    /// Get cursor position (row, col) for debugging.
    pub fn cursor_position(&self) -> (u16, u16) {
        let b = self.engine.buffer();
        (b.cursor_row() as u16, b.x as u16)
    }

    /// Get gate state for testing (hidden from public API).
    #[doc(hidden)]
    pub fn gate_state(&self) -> serde_json::Value {
        self.engine.gate_state()
    }
}