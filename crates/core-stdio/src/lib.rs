//! Stdio JSON-RPC door and the supervised TypeScript core child.
//! Deleted at S8.1 with the existing `pacer-core-bridge` HTTP clients.
pub mod core_child;
mod core_link_impl;
pub mod core_process;
pub mod core_secrets;
pub mod hello;
pub(crate) mod http_ipc;
pub(crate) mod native_start;
pub mod stdio_events;
pub(crate) mod stdio_off;
pub(crate) mod stdio_plugins;
pub(crate) mod stdio_proxy;

pub use http_ipc::http_link;
#[cfg(target_os = "macos")]
pub use native_start::NativeStart;
pub use stdio_proxy::{DoorCheck, run_stdio, run_stdio_blocking};

#[cfg(test)]
mod core_link_tests;
