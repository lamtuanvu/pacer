//! Compatibility adapter to the extracted orchestration domain.
use pacer_foundation::api::CoreError;
use rusqlite::Connection;
pub fn scan(conn: &mut Connection) -> Result<usize, CoreError> {
    pacer_workflow_orchestration::needs_orchestrator::scan::<crate::orchestration_ports::Owner>(
        conn,
    )
}
