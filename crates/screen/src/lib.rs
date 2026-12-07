//! `pacer-screen`: native terminal screen behind a stable facade, matching @xterm/headless 6 on the replay gate.
//! See ADR 0031 and the B5-2 slice plan.

mod engine;
pub mod export;
pub mod replies;
pub mod screen;
pub mod width;

pub use export::ScreenCheckpoint;
pub use replies::Reply;
pub use screen::Screen;
pub use width::width;

/// Default scrollback buffer size, matching `src/session/screen.ts:15`.
pub const DEFAULT_SCROLLBACK: usize = 5000;