//! Core-off effects use the existing native message and task admission owners.
use crate::{
    comment_ops,
    comments::{self, text},
    deliver, err, internal,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use serde_json::{Value, json};
pub struct Native {
    pub start_tasks: bool,
}
fn as_person(ctx: &Ctx) -> Ctx {
    let mut ctx = ctx.clone();
    ctx.env.retain(|key, _| {
        !matches!(
            key.as_str(),
            "CLAUDECODE"
                | "CLAUDE_PID"
                | "CLAUDE_CODE_ENTRYPOINT"
                | "CLAUDE_CODE_EXECPATH"
                | "CODEX_THREAD_ID"
                | "PACER_PLANNER_SESSION"
                | "PACER_ROLE"
                | "PACER_TASK_ID"
                | "PACER_WORK_GRANT"
                | "PACER_RUN_GRANT"
                | "PACER_ENFORCEMENT_TOKEN"
                | "PACER_ASSISTANT_GRANT"
        ) && !key.starts_with("CODEX_SANDBOX")
            && !(key.starts_with("CLAUDE_CODE_")
                && (key.contains("SESSION") || key.contains("MESSAGING")))
    });
    ctx.env
        .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
    ctx
}
impl deliver::Effects for Native {
    fn may_start(&self) -> bool {
        self.start_tasks
    }
    fn message<'a>(&'a mut self, ctx: &'a Ctx, input: Value) -> OpFuture<'a> {
        Box::pin(async move {
            let ctx = as_person(ctx);
            let mut bridge = pacer_message_turns::NativeBridge { ctx: ctx.clone() };
            pacer_messaging_ops::msg_writes::call(&ctx, "msg.send", input, &mut bridge).await
        })
    }
    fn delegate<'a>(&'a mut self, ctx: &'a Ctx, input: Value) -> OpFuture<'a> {
        Box::pin(async move {
            if !self.start_tasks {
                return Err(err(
                    Code::NotAllowed,
                    "Sending comments to a new agent is for the person.",
                ));
            }
            match pacer_task_ops::task_delegation_ops::admit(
                &as_person(ctx),
                "task.delegate",
                &input,
            )? {
                pacer_task_ops::task_delegation_ops::Admission::Native(result) => Ok(result),
                _ => Err(err(
                    Code::Unavailable,
                    "task admission requires the native core-off service",
                )),
            }
        })
    }
}
pub fn send(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = comment_ops::clean(p, &["id", "threads", "view", "new_agent"])?;
        let _: pacer_canvas_protocol::CanvasCommentSendParams = params(p.clone())?;
        if let Some(ids) = p["threads"].as_array()
            && (ids.is_empty() || ids.len() > 2000)
        {
            return Err(crate::invalid(
                "threads must contain between 1 and 2000 ids",
            ));
        }
        let (ctx, me) = comment_ops::identity(ctx)?;
        comment_ops::person(&me, "Sending comments to an agent is for the person.")?;
        let db = comments::db(&ctx)?;
        comment_ops::access(&ctx, &db, text(&p, "id"))?;
        let all = comments::list(&db, text(&p, "id"))?;
        let new = p["new_agent"] == true;
        let chosen = if p.get("threads").is_some() {
            deliver::strings(&p["threads"])
        } else {
            all.iter()
                .filter(|t| {
                    t["state"] != "resolved"
                        && (t["delivery"] == "draft" || new && t["delivery"] == "queued")
                        && p.get("view").is_none_or(|v| t["anchor"]["view"] == *v)
                })
                .map(|t| text(t, "id").into())
                .collect()
        };
        if chosen.is_empty() {
            return Err(err(Code::Conflict, "there are no draft comments to send"));
        }
        let batches = deliver::send_with(
            &ctx,
            text(&p, "id"),
            p["view"].as_str(),
            &chosen,
            new,
            &mut Native { start_tasks: true },
        )
        .await?;
        let threads = chosen
            .iter()
            .map(|id| comments::load(&db, id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"batches":batches,"threads":threads}))
    })
}
/// The comment is already durable: a refusal leaves it as a draft, just as TypeScript does.
pub async fn as_written(ctx: &Ctx, me: &str, t: Value) -> Result<Value, CoreError> {
    let mut batch = None;
    let id = text(&t, "id").to_owned();
    if me == "human"
        && t["delivery"] == "draft"
        && crate::store::project(&comments::db(ctx)?, text(&t, "projectId"))?["sendMode"]
            == "immediate"
    {
        match deliver::send_with(
            ctx,
            text(&t, "projectId"),
            None,
            std::slice::from_ref(&id),
            false,
            &mut Native { start_tasks: true },
        )
        .await
        {
            Ok(mut bs) => {
                batch = bs.pop();
            }
            Err(e) => eprintln!("canvas immediate send: {}", e.message),
        }
    }
    crate::comment_events::publish(ctx, Some(std::slice::from_ref(&id)))?;
    let mut out = json!({"thread":comment_ops::shown(comments::load(&comments::db(ctx)?,&id)?,me)});
    if let Some(b) = batch {
        out["batch"] = b;
    }
    Ok(out)
}
pub struct DeliveryLoop {
    ctx: Ctx,
    runtime: tokio::runtime::Handle,
}
impl DeliveryLoop {
    pub fn new(ctx: Ctx) -> Result<Self, CoreError> {
        Ok(Self {
            ctx,
            runtime: tokio::runtime::Handle::try_current().map_err(internal)?,
        })
    }
}
impl pacer_runtime::Loop for DeliveryLoop {
    fn name(&self) -> pacer_runtime::LoopName {
        pacer_runtime::LoopName::new("canvas-delivery")
    }
    fn schedule(&self) -> pacer_runtime::Schedule {
        let interval = std::time::Duration::from_secs(15);
        #[cfg(feature = "test-seams")]
        let interval = self
            .ctx
            .env
            .get("PACER_TEST_CANVAS_DELIVERY_INTERVAL_MS")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map(std::time::Duration::from_millis)
            .unwrap_or(interval);
        pacer_runtime::Schedule::every(interval)
            .first_delay(std::time::Duration::from_millis(1500).min(interval))
    }
    fn tick(
        &self,
        _: &pacer_runtime::TickCx,
    ) -> Result<pacer_runtime::TickReport, pacer_runtime::LoopError> {
        self.runtime
            .block_on(deliver::tick(
                &self.ctx.at_now(),
                &mut Native { start_tasks: false },
            ))
            .map_err(pacer_runtime::LoopError::msg)?;
        Ok(pacer_runtime::TickReport::done())
    }
}
