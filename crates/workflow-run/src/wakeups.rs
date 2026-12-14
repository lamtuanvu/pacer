//! Compatibility adapter to the extracted orchestration domain.
use pacer_foundation::api::CoreError;
pub use pacer_workflow_orchestration::wakeups::Wakeup;
use rusqlite::Connection;
pub fn enqueue(
    db: &Connection,
    run: &str,
    cause: &str,
    reference: &str,
    by_person: bool,
    now: f64,
) -> Result<(), CoreError> {
    pacer_workflow_orchestration::wakeups::enqueue::<crate::orchestration_ports::Owner>(
        db, run, cause, reference, by_person, now,
    )
}

pub use pacer_workflow_orchestration::wakeups::claim;
pub use pacer_workflow_orchestration::wakeups::claimed;
pub use pacer_workflow_orchestration::wakeups::coalesced;
pub use pacer_workflow_orchestration::wakeups::complete;
pub use pacer_workflow_orchestration::wakeups::open;
pub use pacer_workflow_orchestration::wakeups::release;
