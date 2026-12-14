//! Native operation dispatch for the HTTP and stdio front doors.
pub mod core_link;
pub mod native;

pub use core_link::{CoreLink, PluginChannel};
