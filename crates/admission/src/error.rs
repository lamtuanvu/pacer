//! Admission failures. Messages match the TypeScript refusals where callers show them.
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AdmissionError {
    /// Rejected input, or unreadable, foreign or unsafe admission evidence.
    #[error("invalid desktop admission request: {0}")]
    Invalid(&'static str),
    /// An update reservation or reconciliation fence blocks new work.
    #[error("Desktop update maintenance is reserved")]
    Reserved,
    /// The admission database stayed locked past the busy timeout; retry later.
    #[error("Desktop coordination is unavailable")]
    Busy,
    /// A different transaction already holds the reservation.
    #[error("Desktop reservation conflict")]
    Conflict,
    /// A desktop service adoption is still pending (`assertNoPendingAdoption`).
    #[error("Desktop service adoption is pending")]
    AdoptionPending,
}

pub(crate) fn denied() -> AdmissionError {
    AdmissionError::Invalid("desktop work lease")
}
