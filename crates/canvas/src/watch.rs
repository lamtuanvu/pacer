//! Debounced filesystem hints and a five-second poll. Clock/poll policy is explicit
//! and testable without sleeps; watcher handles belong to the scheduler loop.
use crate::{scan, store};
use notify::{RecursiveMode, Watcher};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
static GENERATION: AtomicU64 = AtomicU64::new(0);
pub fn changed() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}
#[derive(Default)]
pub struct Timing {
    last_poll: Option<f64>,
    pending: Option<(f64, f64)>,
}
impl Timing {
    pub fn poke(&mut self, now: f64) {
        let first = self.pending.map_or(now, |p| p.0);
        self.pending = Some((first, now));
    }
    pub fn due(&mut self, now: f64) -> bool {
        let poll = self
            .last_poll
            .is_none_or(|last| now - last >= 5.0 || now < last);
        let debounce = self
            .pending
            .is_some_and(|(first, last)| now - last >= 0.12 || now - first >= 1.0);
        if poll || debounce {
            self.last_poll = Some(now);
            self.pending = None;
            true
        } else {
            false
        }
    }
}
struct State {
    generation: u64,
    watcher: Option<notify::RecommendedWatcher>,
    roots: HashSet<PathBuf>,
    timing: Timing,
}
pub struct CanvasLoop {
    ctx: Ctx,
    events: Arc<Mutex<bool>>,
    state: Mutex<State>,
}
impl CanvasLoop {
    pub fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            events: Arc::new(Mutex::new(false)),
            state: Mutex::new(State {
                generation: 0,
                watcher: None,
                roots: HashSet::new(),
                timing: Timing::default(),
            }),
        }
    }
    pub fn poll(&self, ctx: &Ctx) -> Result<(), CoreError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.watcher.is_none() {
            let events = self.events.clone();
            state.watcher = notify::RecommendedWatcher::new(
                move |result: notify::Result<notify::Event>| {
                    if result.is_ok() {
                        *events.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    }
                },
                notify::Config::default().with_follow_symlinks(false),
            )
            .ok();
        }
        let dirty = std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
        #[cfg(feature = "test-seams")]
        let dirty = dirty
            && ctx
                .env
                .get("PACER_TEST_CANVAS_LOST_EVENTS")
                .map(String::as_str)
                != Some("1");
        if dirty {
            state.timing.poke(ctx.now);
        }
        let generation = GENERATION.load(Ordering::Relaxed);
        let refresh = generation != state.generation;
        state.generation = generation;
        if !state.timing.due(ctx.now) && !refresh {
            return Ok(());
        }
        let db = store::db(ctx)?;
        let mut roots = HashSet::new();
        for id in store::ids(&db)? {
            let s = match scan::state(ctx, &id) {
                Ok(s) => s,
                Err(error) => {
                    eprintln!("canvas scan {id}: {error}");
                    continue;
                }
            };
            crate::check::poke(ctx, &id);
            for v in s["views"].as_array().into_iter().flatten() {
                if let Some(root) = v["root"].as_str() {
                    let path = PathBuf::from(root);
                    if path.is_dir() {
                        roots.insert(path);
                    }
                }
            }
        }
        let removed: Vec<_> = state.roots.difference(&roots).cloned().collect();
        let added: Vec<_> = roots.difference(&state.roots).cloned().collect();
        if let Some(watcher) = &mut state.watcher {
            for root in removed {
                let _ = watcher.unwatch(&root);
            }
            for root in added {
                let _ = watcher.watch(&root, RecursiveMode::Recursive);
            }
        }
        state.roots = roots;
        Ok(())
    }
}
impl Loop for CanvasLoop {
    fn name(&self) -> LoopName {
        LoopName::new("canvas")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_millis(50))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        self.poll(&self.ctx.at_now()).map_err(LoopError::msg)?;
        Ok(TickReport::done())
    }
}
/// Canvas task views pin their repository while they exist.
pub struct CanvasHolds;
impl pacer_config_ops::repo_ops::RepoHolds for CanvasHolds {
    fn hold(&self, ctx: &Ctx, key: &str) -> Option<String> {
        let fail = || Some("cannot verify canvas repository holds".to_owned());
        let db = match store::db(ctx) {
            Ok(db) => db,
            Err(_) => return fail(),
        };
        let ids = match store::ids(&db) {
            Ok(ids) => ids,
            Err(_) => return fail(),
        };
        for id in ids {
            let p = match store::project(&db, &id) {
                Ok(p) => p,
                Err(_) => return fail(),
            };
            let views = match crate::views::discover(ctx, &db, &p) {
                Ok(v) => v,
                Err(_) => return fail(),
            };
            if views.iter().any(|v| !v["taskId"].is_null())
                && let Some(repo) = p["repo"].as_str()
                && pacer_repos::repo_key_for(&ctx.pacer_home, repo) == key
            {
                return Some("a canvas task view holds this repository".into());
            }
        }
        None
    }
}
pub fn register_holds() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| pacer_config_ops::repo_ops::set_repo_holds(Box::new(CanvasHolds)));
}
