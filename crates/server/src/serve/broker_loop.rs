//! S5.7: the native messaging broker. The runtime owns its lease, single flight and restarts.
use super::status_loops::StatusParts;
use pacer_foundation::Ctx;
use pacer_messaging_ops::broker::{self, Effects};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport};
use pacer_store::{StoreError, TaskStore, messages};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) struct BrokerLoop(pub StatusParts);
impl Loop for BrokerLoop {
    fn name(&self) -> LoopName {
        LoopName::new("msg-broker")
    }
    fn schedule(&self) -> Schedule {
        let every = Duration::from_secs(15);
        #[cfg(feature = "test-seams")]
        let every = self
            .0
            .ctx
            .env
            .get("PACER_TEST_BROKER_INTERVAL_MS")
            .and_then(|s| s.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(every);
        Schedule::every(every)
            .first_delay(every)
            .deadline(Duration::from_secs(10))
            .phase(StopPhase::Intake)
    }
    fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError> {
        if cx.is_cancelled() {
            return Ok(TickReport::done());
        }
        let ctx = self.0.ctx.at_now();
        #[cfg(feature = "test-seams")]
        {
            // One-shot fault files are removed before acting, so the restarted loop can recover.
            if std::fs::remove_file(ctx.pacer_home.join(".test-broker-panic")).is_ok() {
                panic!("seam: bad broker row");
            }
            if let Ok(ms) = std::fs::read_to_string(ctx.pacer_home.join(".test-broker-slow-ms")) {
                let _ = std::fs::remove_file(ctx.pacer_home.join(".test-broker-slow-ms"));
                if let Ok(ms) = ms.trim().parse::<u64>() {
                    std::thread::sleep(Duration::from_millis(ms.min(5000)));
                }
            }
        }
        let status = self
            .0
            .handle
            .block_on(self.0.cache.get())
            .map_err(|e| LoopError::msg(e.message))?;
        let Some(mode) = status["mode"].as_str() else {
            return Ok(TickReport::done());
        };
        broker::tick(&ctx, mode, &mut NativeEffects { ctx: ctx.clone() })
            .map_err(LoopError::msg)?;
        Ok(TickReport::done())
    }
}
struct NativeEffects {
    ctx: Ctx,
}
impl Effects for NativeEffects {
    fn can_spend(&mut self, task: Option<&Value>) -> bool {
        let id = task.and_then(|t| {
            t.pointer("/run/executor")
                .and_then(Value::as_str)
                .or_else(|| t["attempts"].as_array()?.last()?["executor"].as_str())
        });
        let Some(id) = id else {
            return true;
        };
        pacer_config::strategy::load_strategy(&self.ctx.pacer_home)
            .ok()
            .is_none_or(|s| pacer_dispatch_ops::guards::executor_guard(&self.ctx, &s, id).is_none())
    }
    fn deliver(&mut self, to: &str) -> broker::Result<String> {
        pacer_message_turns::deliver(
            &self.ctx,
            to,
            None,
            pacer_message_turns::Source {
                automatic: true,
                replay: false,
            },
        )
        .map(|v| v["delivery"].as_str().unwrap_or("queued").to_owned())
        .map_err(|e| StoreError::Io(std::io::Error::other(e.message)))
    }
    fn stop(&mut self, task: &Value, pings: Option<i64>) -> broker::Result<bool> {
        // Rework broker stop and retry semantics before enabling production no-progress detection.
        let mut db = TaskStore::open(&self.ctx.pacer_home)?;
        let id = task["id"].as_str().ok_or(StoreError::InvalidRecord)?;
        let mut marked = false;
        db.update_current(id,self.ctx.now,|t| {
            if t["state"]!="running" || t["run"]["dir"]!=task["run"]["dir"] || t["run"]["startedAt"]!=task["run"]["startedAt"] || !t["run"].is_object() {return Ok(());}
            if let Some(pings)=pings {
                if t["unresponsive"]["attempt"]==t["run"]["attempt"] {return Ok(());}
                t["unresponsive"]=json!({"attempt":t["run"]["attempt"],"pings":pings});
            }
            t["stopPending"]=json!({"requestedAt":self.ctx.now,"attempt":t["run"]["attempt"],"providerId":t["executorProvider"],"graceMs":5000,"reason":"broker"});
            marked=true;
            Ok(())
        })?;
        if marked && pings.is_some() {
            let node = format!("task:{id}");
            let ids:Vec<String>=db.connection()?.prepare("SELECT id FROM messages WHERE sender='broker' AND recipient=? AND kind='nudge' AND status<>'read'")?.query_map([&node],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
            messages::mark_read(
                &mut db,
                &node,
                &ids.iter().map(String::as_str).collect::<Vec<_>>(),
                self.ctx.now,
            )?;
        }
        Ok(marked)
    }
    fn publish(&mut self, node: &str, row: Option<Value>) {
        let data = match row {
            Some(value) => json!({"kind":"liveness","id":node,"value":value}),
            None => json!({"kind":"liveness","id":node,"removed":true}),
        };
        pacer_store::publish(&self.ctx, &[json!({"type":"entity","data":data})]);
    }
    fn review(&mut self, task: &Value) -> broker::Result<()> {
        let mut db = TaskStore::open(&self.ctx.pacer_home)?;
        match pacer_lifecycle::request_review(
            &mut db,
            task["id"].as_str().unwrap_or(""),
            "This conversation is stalled and needs a decision.",
            None,
            self.ctx.now,
        ) {
            Ok(_) | Err(pacer_lifecycle::RequestReviewError::Conflict { .. }) => Ok(()),
            Err(error) => Err(StoreError::Io(std::io::Error::other(format!("{error:?}")))),
        }
    }
}
