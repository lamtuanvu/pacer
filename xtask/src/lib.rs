//! Workspace maintenance checks.
pub mod catalog;
pub mod deps;
pub mod docs;
pub mod r#gen;
pub mod loc;
pub mod plugin_schema;
pub mod ts_types;
pub use r#gen::{generate, generate_for, targets};
