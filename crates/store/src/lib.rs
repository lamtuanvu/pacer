//! Durable task, activity and event stores. `tasks.db` is the only task record:
//! TypeScript task JSON is imported once and never written (design §3.3, A5).
pub mod activity;
pub mod assistant;
pub mod attachments;
pub mod conversations;
pub mod db_open;
mod file;
mod locked;
pub use locked::LockedTask;
pub mod messages;
pub mod outbox;
mod outbox_index;
pub use outbox_index::{OutboxReplay, read_outbox_replay};
pub mod owner;
pub mod publish;
pub mod read_only;
pub mod record;
mod retention;
mod task;
pub mod transition;

pub use activity::{
    ActivityOptions, ActivityPage, append_activity, read_activity, rotate_activity,
};
pub use outbox::{append_outbox, read_latest, read_outbox_since, reduce};
pub use owner::{ChangeNotifier, StoreOwner};
pub use publish::{
    BeforeAppend, PublishReport, notify_published, on_publish, publish, publish_config_change,
    publish_with, publish_with_hooks,
};
pub use record::{TaskRecord, TaskState};
pub use retention::{PruneResult, PrunedTask, prune_at, prune_unless, prune_with, restore_at};
pub use task::{
    ImportReport, JSON_IMPORT_MARKER, JSON_RECOVERY_PREFIX, SCHEMA_VERSION, StoreError, TaskFilter,
    TaskStore, awaits_answer, is_task_id, recover_from_json, retention_eligible, settled_at,
};
pub use transition::Transition;
