//! Canvas project and board ownership, jailed files, revisions and scan-driven events.
#![allow(clippy::result_large_err)]
pub mod attach;
#[cfg(test)]
#[path = "attach/tests.rs"]
mod attach_tests;
pub mod check;
pub mod comment_events;
pub mod comment_ops;
#[cfg(test)]
#[path = "comments/tests.rs"]
mod comment_tests;
pub mod comments;
pub mod deliver;
pub mod delivery_host;
#[cfg(test)]
#[path = "deliver/tests.rs"]
mod delivery_tests;
pub mod delivery_text;
pub mod files;
pub mod findings;
mod guard;
mod jail;
pub mod ops;
pub mod preview;
pub mod project;
pub mod report;
pub mod scan;
mod schema;
mod signatures;
pub mod store;
#[cfg(test)]
mod tests;
pub mod views;
pub mod wait;
pub mod watch;
use pacer_foundation::api::{Code, CoreError};
pub(crate) fn err(code: Code, text: impl Into<String>) -> CoreError {
    CoreError::new(code, text)
}
pub(crate) fn internal(e: impl std::fmt::Display) -> CoreError {
    err(Code::Internal, e.to_string())
}
pub(crate) fn invalid(e: impl Into<String>) -> CoreError {
    err(Code::InvalidInput, e)
}
pub(crate) fn locked<T>(
    ctx: &pacer_foundation::Ctx,
    f: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    pacer_foundation::lock::with_lock(ctx, "canvas", Default::default(), f).map_err(internal)?
}
