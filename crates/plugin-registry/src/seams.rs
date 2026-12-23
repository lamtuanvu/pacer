//! The seams of the pieces that build on this registry. Each is a trait with a safe
//! default so the registry runs, and is testable, before they land.
//!
//! - [`LifecycleObserver`] is for S2.14 (tool and UI epochs): it hears starts, stops and
//!   crashes. The default hears nothing.
//! - [`Observations`] is for policy plugins (S2.13): task reads and the event feed.
//!
//! The capability brokers (S2.12) are not a seam: they live in [`crate::session`], and the
//! caller of a call decides what the call may reach through its [`crate::CallSeal`].

pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// What happened to a plugin process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifecycle {
    Started { pid: Option<u32> },
    Ready,
    Stopped,
    Crashed { reason: String },
    HandshakeRefused { reason: String },
}

pub trait LifecycleObserver: Send + Sync {
    fn event(&self, plugin: &str, event: &Lifecycle);
}

/// Hears nothing.
pub struct Silent;

impl LifecycleObserver for Silent {
    fn event(&self, _plugin: &str, _event: &Lifecycle) {}
}

/// Task reads and the event feed for policy plugins (S2.13): the service answers them from
/// the same projections as the public operations. With none installed, `tasks.read` and
/// `events.subscribe` are denied.
pub trait Observations: Send + Sync {
    /// `{task}`: the task detail, or `{task: null}`; engine-owned kinds are hidden.
    fn task<'a>(
        &'a self,
        ctx: &'a pacer_foundation::Ctx,
        id: &'a str,
    ) -> BoxFuture<'a, Result<serde_json::Value, String>>;
    /// `{tasks}`: at most `limit` tasks in `states`, engine-owned kinds hidden.
    fn tasks<'a>(
        &'a self,
        ctx: &'a pacer_foundation::Ctx,
        states: Option<Vec<String>>,
        limit: usize,
    ) -> BoxFuture<'a, Result<serde_json::Value, String>>;
    /// Events after `cursor`, as the public event feed gives them.
    fn events(
        &self,
        ctx: &pacer_foundation::Ctx,
        cursor: u64,
    ) -> Result<pacer_plugin_host::EventBatch, String>;
}

/// The skill files of enabled plugins in the connected harnesses (`syncPluginSkills`). The planner crates
/// are beside this one, so the process that has them sets it.
pub trait SkillFollow: Send + Sync {
    /// Plugin `id` was enabled (`taking`), disabled or removed: bring the harnesses in line. The lines are
    /// what the person should know. Blocks.
    fn follow(&self, ctx: &pacer_foundation::Ctx, id: &str, taking: bool) -> Vec<String>;
}

static SKILLS: std::sync::OnceLock<std::sync::Arc<dyn SkillFollow>> = std::sync::OnceLock::new();

/// Set once per process; a later call is ignored.
pub fn set_skill_follow(follow: std::sync::Arc<dyn SkillFollow>) {
    let _ = SKILLS.set(follow);
}

pub(crate) fn skill_follow() -> Option<std::sync::Arc<dyn SkillFollow>> {
    SKILLS.get().cloned()
}
