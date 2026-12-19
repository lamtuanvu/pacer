//! The decision hooks the drain asks before it ranks (`src/classify/classifier-hooks.ts`):
//! `taskKind` classifies a task with no kind, and `filterExecutors` keeps only the capable
//! runners for work the difficulty decision calls easy. Every answer is cached per task and
//! brief, so a queued task is asked once, not on every tick. A failure of any kind leaves the
//! task's own kind and the ranked runners as they were.
use pacer_foundation::Ctx;
use pacer_routing::{
    classifier::default_adapters,
    classify::{Ask, Config, Decision, KINDS, decide, state_hash, task_kind_state},
    runner::{resolve_runner, truthy},
};
use serde_json::{Value, json};
use std::{
    io::Read,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

/// How many answers are kept; the oldest read goes first.
const KEPT: usize = 500;
const LS_FILES: Duration = Duration::from_secs(3);

struct Recent<T>(Vec<(String, T)>);

impl<T: Clone> Recent<T> {
    fn get(&mut self, key: &str) -> Option<T> {
        let at = self.0.iter().position(|(k, _)| k == key)?;
        let entry = self.0.remove(at);
        let value = entry.1.clone();
        self.0.push(entry);
        Some(value)
    }

    fn set(&mut self, key: String, value: T) {
        self.0.retain(|(k, _)| *k != key);
        self.0.push((key, value));
        if self.0.len() > KEPT {
            self.0.remove(0);
        }
    }
}

static KINDS_ASKED: Mutex<Recent<Option<String>>> = Mutex::new(Recent(Vec::new()));
static SCORES_ASKED: Mutex<Recent<Option<f64>>> = Mutex::new(Recent(Vec::new()));

fn kind_state(task: &Value) -> Value {
    let brief = &task["brief"];
    task_kind_state(
        brief["goal"].as_str().unwrap_or_default(),
        brief["scope"].as_str(),
        brief["context"].as_str(),
        brief["constraints"].as_str(),
        task["kind"].as_str(),
    )
}

fn key(ctx: &Ctx, task: &Value, state: &Value) -> String {
    format!(
        "{}\0{}\0{}",
        ctx.pacer_home.display(),
        task["id"].as_str().unwrap_or_default(),
        state_hash(state)
    )
}

/// `hooks.taskKind`: the kind the task is ranked for. A tagged kind stands (the rules answer it
/// for the log) unless `verify_kind` asks the adapter; a kind-less task takes the adapter's
/// answer only when a `classifier` section is configured.
pub(super) fn task_kind(ctx: &Ctx, strategy: &Value, task: &Value) -> Option<String> {
    let current = task["kind"].as_str().map(str::to_owned);
    let state = kind_state(task);
    let key = key(ctx, task, &state);
    if let Ok(mut asked) = KINDS_ASKED.lock()
        && let Some(hit) = asked.get(&key)
    {
        return hit;
    }
    let config = Config::from_strategy(strategy);
    let tagged = current.is_some() && !config.verify_kind;
    let decided = decide(
        ctx,
        &config,
        &default_adapters(ctx, strategy),
        &Ask {
            decision: Decision::TaskKind,
            state: &state,
            acted_on: tagged || config.configured,
            task_id: task["id"].as_str(),
            use_adapter: tagged.then_some("rules"),
        },
    );
    let kind = match decided {
        Ok(decided) if !tagged && config.configured => decided
            .answer
            .value
            .as_str()
            .filter(|v| KINDS.contains(v))
            .map(str::to_owned)
            .or(current),
        _ => current,
    };
    if let Ok(mut asked) = KINDS_ASKED.lock() {
        asked.set(key, kind.clone());
    }
    kind
}

/// `hooks.filterExecutors`: with `max_for_cheap` set and a difficulty below it, only the runners
/// of the capable tier, when there are any; otherwise `ranked` as it came.
pub(super) fn filter_executors(
    ctx: &Ctx,
    strategy: &Value,
    task: &Value,
    ranked: &[String],
) -> Vec<String> {
    let config = Config::from_strategy(strategy);
    let threshold = config.max_for_cheap;
    let state = kind_state(task);
    let key = key(ctx, task, &state);
    let cached = SCORES_ASKED.lock().ok().and_then(|mut s| s.get(&key));
    let score = cached.unwrap_or_else(|| {
        let kind = KINDS_ASKED
            .lock()
            .ok()
            .and_then(|mut k| k.get(&key))
            .unwrap_or_else(|| task["kind"].as_str().map(str::to_owned));
        let adapters = default_adapters(ctx, strategy);
        let files = (threshold > 0.0 || config.has_shadow(Decision::Difficulty, &adapters))
            .then(|| repo_files(task["brief"]["repo"].as_str().unwrap_or_default()))
            .flatten();
        let asked = decide(
            ctx,
            &config,
            &adapters,
            &Ask {
                decision: Decision::Difficulty,
                state: &difficulty_state(task, &state, kind.as_deref(), files),
                acted_on: threshold > 0.0,
                task_id: task["id"].as_str(),
                use_adapter: None,
            },
        );
        let score = asked.ok().and_then(|d| d.answer.value.as_f64());
        if let Ok(mut scores) = SCORES_ASKED.lock() {
            scores.set(key, score);
        }
        score
    });
    if threshold > 0.0 && score.is_some_and(|s| s < threshold) {
        let capable: Vec<String> = ranked
            .iter()
            .filter(|id| tier_of(strategy, id) == "capable")
            .cloned()
            .collect();
        if !capable.is_empty() {
            return capable;
        }
    }
    ranked.to_vec()
}

/// `difficultyState`: the task-kind state with the kind, the acceptance flag and the file count.
fn difficulty_state(task: &Value, base: &Value, kind: Option<&str>, files: Option<usize>) -> Value {
    let mut state = base.clone();
    state["kind"] = json!(kind);
    state["has_acceptance"] = json!(truthy(&task["brief"]["acceptance"]));
    state["repo_files"] = json!(files);
    state
}

/// The classifier tier of a runner: `classifier.tiers` first, then `cheap` for an opencode
/// provider and `capable` otherwise. A runner with no provider has none.
fn tier_of(strategy: &Value, id: &str) -> &'static str {
    if strategy["providers"][id].is_null() {
        return "";
    }
    let chosen = strategy["classifier"]["tiers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            resolve_runner(strategy, key)
                .and_then(|r| r["id"].as_str().map(str::to_owned))
                .as_deref()
                == Some(id)
        })
        .find_map(|(_, tier)| tier.as_str());
    match chosen {
        Some("cheap") => "cheap",
        Some("capable") => "capable",
        _ if strategy["providers"][id]["via"] == "opencode" => "cheap",
        _ => "capable",
    }
}

/// `countRepoFiles`: tracked files, or `None` when git does not answer in time.
fn repo_files(repo: &str) -> Option<usize> {
    let mut child = Command::new("git")
        .args(["-C", repo, "ls-files"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + LS_FILES;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status
        .success()
        .then(|| text.lines().filter(|l| !l.is_empty()).count())
}
