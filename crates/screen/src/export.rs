//! Checkpoint export for the native screen.

use serde::{Deserialize, Serialize};

/// A screen checkpoint that can be serialized and restored.
/// Matches the TypeScript `ScreenCheckpoint` semantics (screen.ts:58-69).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenCheckpoint {
    pub cols: u16,
    pub rows: u16,
    pub screen_ansi: String,
}