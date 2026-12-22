//! `service.handover` and `service.work`, answered natively (S4.10).
//!
//! An attempt's `_attempt` wrapper outlives a service restart and an update (S1.10), so there
//! is nothing to hand over for the attempts this service starts: `service.handover` keeps the
//! old reply shape with zero moved and no wait, and never signals a runner (the TypeScript
//! SIGUSR2 protocol is retired). Runners and attempts of the TypeScript era are left to finish
//! on the code they started with; `service.work` marks them `finish_on_old_code`.
mod work;

pub use work::{RunningSession, RunningTask, RunningWork, running_work};

use crate::{object, refuse_enforcement};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};

/// Work-grant callers, whose scope Core checks, forward like every operation while the core is
/// on. With it off nothing forwards: the caller table refuses a grant (SW4-1).
pub fn stays_forwarded(ctx: &Ctx) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    ctx.env
        .get("PACER_WORK_GRANT")
        .is_some_and(|grant| !grant.is_empty())
}

/// `z.object({wait_s: z.number().int().min(0).max(60).optional()})` issue text.
fn wait_s_issue(value: Option<&Value>) -> Option<CoreError> {
    let wait_s = "wait_s";
    let Some(value) = value else {
        return None; // optional
    };
    let mut issues: Vec<String> = Vec::new();
    let _ = int_issues(wait_s, value, 0.0, Some(60.0), &mut issues);
    if issues.is_empty() {
        None
    } else {
        Some(CoreError::new(Code::InvalidInput, issues.join(", ")))
    }
}

/// `z.number().int()` with an inclusive range; dispatch-style issue text.
fn int_issues(
    name: &str,
    value: &Value,
    min: f64,
    max: Option<f64>,
    issues: &mut Vec<String>,
) -> Option<f64> {
    let Some(n) = value.as_f64().filter(|_| value.is_number()) else {
        issues.push(format!(
            "{name}: Invalid input: expected number, received {}",
            received(value)
        ));
        return None;
    };
    if !n.is_finite() || n.fract() != 0.0 {
        issues.push(format!(
            "{name}: Invalid input: expected int, received number"
        ));
        return None;
    }
    if n < min {
        issues.push(format!("{name}: Too small: expected number to be >={min}"));
    } else if let Some(max) = max.filter(|max| n > *max) {
        issues.push(format!("{name}: Too big: expected number to be <={max}"));
    }
    Some(n)
}

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `service.handover` is an upgrade operation (`isUpgradeOperation`): executors are refused with
/// the same message TypeScript gives. `service.work` is not an upgrade op, so executors pass.
pub(crate) const UPGRADE_REFUSAL: &str =
    "PACER_ROLE=executor: upgrades are not allowed from a delegated task.";

fn authorize(ctx: &Ctx, op: &str) -> Result<(), CoreError> {
    if op == "service.handover" && ctx.env.get("PACER_ROLE").map(String::as_str) == Some("executor")
    {
        return Err(CoreError::new(Code::NotAllowed, UPGRADE_REFUSAL));
    }
    refuse_enforcement(ctx)
}

/// The refusals and schema; an admitted request is the reference operation's to run.
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<(), CoreError> {
    authorize(ctx, op)?;
    let map = object(params)?;
    if let Some(error) = wait_s_issue(map.get("wait_s")) {
        return Err(error);
    }
    Ok(())
}

/// `service.handover`: the old reply with zero handed over. While a desktop update can still
/// roll back, or a reservation refuses new work, the reply is `deferred` (the desktop keeps
/// its remembered version and asks again).
pub fn service_handover(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        admit(ctx, "service.handover", &params)?;
        let current = crate::check::current_version();
        let home = &ctx.pacer_home;
        let work = running_work(ctx, current);
        let counts = work.counts();
        if work::desktop_transaction_open(home) || pacer_admission::admission_reserved(home) {
            return Ok(
                json!({"pacer": current, "tasks": counts.tasks, "sessions": counts.sessions,
                "handed_over": 0, "kept_on_previous_runner": 0, "deferred": true,
                "summary": "A desktop update is still finishing; running work hands over when it commits."}),
            );
        }
        let kept = counts.older_runners;
        let summary = upgrade_summary(
            &format!("Updated to v{current}."),
            counts.tasks,
            counts.sessions,
            kept,
        );
        // One line per handover request, as before, so update evidence can count them.
        eprintln!("pacer: handover (request): signalled=0; {summary}");
        Ok(
            json!({"pacer": current, "tasks": counts.tasks, "sessions": counts.sessions,
            "handed_over": 0, "kept_on_previous_runner": kept, "summary": summary}),
        )
    })
}

/// `service.work`: running tasks and live session hosts with versions only, never paths.
pub fn service_work(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        admit(ctx, "service.work", &params)?;
        Ok(running_work(ctx, crate::check::current_version()).to_json())
    })
}

/// `upgradeSummary` in `src/tasks/handover-service.ts`.
pub fn upgrade_summary(prefix: &str, tasks: usize, sessions: usize, kept: usize) -> String {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    format!(
        "{prefix} {} and {} kept running; {kept} stayed on the previous runner.",
        plural(tasks, "task"),
        plural(sessions, "session")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacer_foundation::api::Code;

    fn ctx(env: &[(&str, &str)]) -> Ctx {
        let env = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Ctx::with("/nonexistent".into(), "/nonexistent".into(), env, 1.0)
    }

    fn err(params: Value) -> Option<(Code, String)> {
        let c = ctx(&[]);
        match admit(&c, "service.handover", &params) {
            Ok(()) => None,
            Err(e) => Some((e.code, e.message)),
        }
    }

    #[test]
    fn admits_valid_handover_params() {
        assert_eq!(admit(&ctx(&[]), "service.handover", &json!({})), Ok(()));
        assert_eq!(
            admit(&ctx(&[]), "service.handover", &json!({"wait_s": 0})),
            Ok(())
        );
        assert_eq!(
            admit(&ctx(&[]), "service.handover", &json!({"wait_s": 60})),
            Ok(())
        );
        assert_eq!(admit(&ctx(&[]), "service.handover", &json!(null)), Ok(()));
        // Unknown keys are dropped by the loose z.object.
        assert_eq!(
            admit(
                &ctx(&[]),
                "service.handover",
                &json!({"wait_s": 5, "extra": true})
            ),
            Ok(())
        );
    }

    #[test]
    fn wait_s_issues_match_zod() {
        assert_eq!(
            err(json!([])),
            Some((
                Code::InvalidInput,
                "params: Invalid input: expected object, received array".into()
            ))
        );
        assert_eq!(
            err(json!({"wait_s": "5"})),
            Some((
                Code::InvalidInput,
                "wait_s: Invalid input: expected number, received string".into()
            ))
        );
        assert_eq!(
            err(json!({"wait_s": 1.5})),
            Some((
                Code::InvalidInput,
                "wait_s: Invalid input: expected int, received number".into()
            ))
        );
        assert_eq!(
            err(json!({"wait_s": -1})),
            Some((
                Code::InvalidInput,
                "wait_s: Too small: expected number to be >=0".into()
            ))
        );
        assert_eq!(
            err(json!({"wait_s": 61})),
            Some((
                Code::InvalidInput,
                "wait_s: Too big: expected number to be <=60".into()
            ))
        );
    }

    #[test]
    fn refuses_enforcement_identity() {
        let c = ctx(&[("PACER_ENFORCEMENT_TOKEN", "t")]);
        assert!(matches!(
            admit(&c, "service.handover", &json!({})),
            Err(e) if e.code == Code::NotAllowed
        ));
        assert!(matches!(
            admit(&c, "service.work", &json!({})),
            Err(e) if e.code == Code::NotAllowed
        ));
    }

    #[test]
    fn refuses_handover_for_executors_but_lets_work_through() {
        let c = ctx(&[("PACER_ROLE", "executor")]);
        let refused = admit(&c, "service.handover", &json!({}));
        assert!(matches!(
            refused,
            Err(e) if e.code == Code::NotAllowed && e.message == UPGRADE_REFUSAL
        ));
        // `service.work` is not an upgrade operation; executors pass.
        assert_eq!(admit(&c, "service.work", &json!({})), Ok(()));
    }

    #[test]
    fn stays_forwarded_for_work_grant_callers() {
        assert!(stays_forwarded(&ctx(&[("PACER_WORK_GRANT", "g")])));
        assert!(!stays_forwarded(&ctx(&[])));
        assert!(!stays_forwarded(&ctx(&[("PACER_WORK_GRANT", "")])));
    }
}
