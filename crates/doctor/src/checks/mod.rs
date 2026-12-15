//! The checks S4 owns: service, install records, hooks, notifications, the link and the
//! host's removable volumes. Strategy-shaped checks (usage, logins, models) belong to the S1
//! and S2 crates and register through the same trait.
mod activity;
mod hooks;
mod install;
mod link;
pub(crate) mod notifications;
mod service;
mod strategy;
mod update;
mod volumes;

use crate::registry::Registry;

/// A registry with every check this crate owns, in the order the report lists them.
pub fn standard() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(strategy::StrategyChecks)
        .register(hooks::HookChecks)
        .register(volumes::VolumeChecks)
        .register(link::LinkLatency)
        .register(service::ServiceChecks)
        .register(service::HostSocket)
        .register(service::OwnerCheck)
        .register(service::BackgroundWorker)
        .register(activity::Activity)
        .register(update::UpdateCheck)
        .register(install::InstallChecks)
        .register(notifications::Notifications);
    registry
}

pub use strategy::planner_target;

/// Cheap setup readiness: the Claude configuration check, without running diagnostics.
pub fn hook_configuration(ctx: &pacer_foundation::Ctx) -> Option<crate::Check> {
    use crate::registry::DoctorCheck;
    hooks::HookChecks
        .run(&crate::DoctorEnv::system(ctx.clone()))
        .into_iter()
        .find(|check| check.name == "Claude hook configuration")
}
