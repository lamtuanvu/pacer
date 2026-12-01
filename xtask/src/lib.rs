//! Workspace maintenance checks.
pub mod deps;
pub mod r#gen;
pub mod golden;
pub mod loc;
pub use r#gen::{generate, generate_for, targets};
