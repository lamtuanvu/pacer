//! The planners of one request: the canonical bundle, then the installed planner plugins a lane
//! reaches (`registry.find` of TypeScript: the bundle first).
use crate::{
    external::Providers,
    lease::{FilesOnly, ProviderLane},
};
use pacer_agent_connect::{
    engine::Planner,
    ops::{PlannerSource, Registry, Targets},
};
use pacer_foundation::Ctx;
use pacer_planners::{planners, skill_sources::SkillSources, target::StrategyTargets};
use std::sync::Arc;

/// The registry for one request: the compiled-in planners while their bundle is on, then the
/// installed planner plugins `lane` reaches. With the bundle off the compiled-in planners remain
/// only to undo files.
pub fn registry_for(
    ctx: &Ctx,
    skills: Option<Arc<dyn SkillSources>>,
    bundle: bool,
    lane: Option<Arc<dyn ProviderLane>>,
) -> Registry {
    let targets: Arc<dyn Targets> = Arc::new(StrategyTargets { skills });
    let registry =
        Registry::with_targets(if bundle { planners() } else { vec![] }, targets.clone());
    let generic: Vec<Arc<dyn Planner>> = if bundle {
        vec![]
    } else {
        planners()
            .into_iter()
            .map(|p| Arc::new(FilesOnly(p)) as Arc<dyn Planner>)
            .collect()
    };
    match lane {
        Some(lane) => registry.with_external(
            Arc::new(Providers {
                ctx: ctx.clone(),
                lane,
                targets,
            }),
            generic,
        ),
        None => registry.with_external(Arc::new(NoProviders), generic),
    }
}

struct NoProviders;
impl PlannerSource for NoProviders {
    fn find(&self, _: &str) -> Option<Arc<dyn Planner>> {
        None
    }
}
