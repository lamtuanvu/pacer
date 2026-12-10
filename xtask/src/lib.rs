//! Workspace maintenance checks.
pub mod catalog;
pub mod deps;
pub mod r#gen;
pub mod loc;
pub mod ts_types;
pub use r#gen::{generate, generate_for, targets};
