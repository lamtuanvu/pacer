//! The scripted fake driver: speaks the scripted JSONL stub's tiny protocol
//! (`crates/acceptance/src/stub.rs`). Compiled only under `test-seams`, so a
//! release build carries no fake driver.

use crate::driver::{
    AdapterError, AgentDriver, AgentEvent, Answer, AttemptPlan, Channel, Coverage, DriverId,
    DriverState, HarnessProbe, JournalLine, LaunchSpec, PermissionProfile, ProgressKind, RequestId,
    RequestKind, RunnerSpec, SessionRef, Support, TaskView, TurnInput, TurnRef, TurnStatus,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct FakeDriver;

fn id_of(msg: &Value) -> RequestId {
    RequestId(msg.get("id").cloned().unwrap_or(Value::Null))
}

impl AgentDriver for FakeDriver {
    fn id(&self) -> DriverId {
        DriverId("fake".into())
    }

    fn supports(&self, _: &RunnerSpec, _: &HarnessProbe) -> Support {
        Support::Yes
    }

    fn launch(
        &self,
        _: &TaskView,
        r: &RunnerSpec,
        a: &AttemptPlan,
    ) -> Result<LaunchSpec, AdapterError> {
        Ok(LaunchSpec {
            argv: vec![r.executor.clone()],
            env: BTreeMap::new(),
            profile: a.launch.profile.clone(),
            session: a.session.clone(),
        })
    }

    fn open(&self, _: &mut dyn Channel, _: &LaunchSpec) -> Result<SessionRef, AdapterError> {
        Ok(SessionRef {
            id: "fake-session".into(),
        })
    }

    fn send_turn(
        &self,
        ch: &mut dyn Channel,
        _: &SessionRef,
        input: &TurnInput,
    ) -> Result<TurnRef, AdapterError> {
        let id = ch.next_id();
        ch.write(&json!({"type": "user", "id": id, "text": input.text}))?;
        Ok(TurnRef { id })
    }

    fn answer(
        &self,
        ch: &mut dyn Channel,
        req: &RequestId,
        a: &Answer,
    ) -> Result<(), AdapterError> {
        ch.write(&json!({"type": "answer", "id": req.0, "value": a.value}))
    }

    fn interrupt(&self, ch: &mut dyn Channel, _: &TurnRef) -> Result<(), AdapterError> {
        ch.write(&json!({"type": "interrupt"}))
    }

    fn close(&self, _: &mut dyn Channel) {}

    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent> {
        if line.dir == crate::driver::Dir::In {
            if line.msg.get("type").and_then(Value::as_str) == Some("user") {
                st.0 = json!({"turn": line.msg.get("id").cloned().unwrap_or(Value::Null)});
            }
            return vec![];
        }
        let msg = &line.msg;
        match msg.get("type").and_then(Value::as_str) {
            Some("result") => {
                let status = match msg.get("status").and_then(Value::as_str) {
                    Some("completed") => TurnStatus::Completed,
                    Some("interrupted") => TurnStatus::Interrupted,
                    _ => TurnStatus::Failed {
                        category: "error".into(),
                        text: msg
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    },
                };
                vec![AgentEvent::TurnEnded {
                    status,
                    final_text: msg.get("text").and_then(Value::as_str).map(str::to_string),
                }]
            }
            Some("api_retry") => vec![AgentEvent::Retry {
                category: msg
                    .get("category")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                delay_ms: msg.get("delay_ms").and_then(Value::as_u64).unwrap_or(0),
            }],
            Some("usage") => vec![AgentEvent::Usage {
                tokens: msg
                    .get("tokens")
                    .and_then(Value::as_object)
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                            .collect()
                    })
                    .unwrap_or_default(),
                cost: msg.get("cost_usd").and_then(Value::as_f64),
                coverage: Coverage::Measured,
            }],
            Some("request") => {
                let kind = match msg.get("kind").and_then(Value::as_str) {
                    Some("question") => RequestKind::Question,
                    _ => RequestKind::Permission,
                };
                vec![AgentEvent::Request {
                    id: id_of(msg),
                    kind,
                    summary: msg
                        .get("text")
                        .or_else(|| msg.get("tool"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                }]
            }
            Some(_) => vec![AgentEvent::Progress {
                kind: ProgressKind::Text,
            }],
            None => vec![],
        }
    }

    /// Permission requests are allowed under `autonomous`. An unknown request
    /// kind fails closed: it is declined, never left hanging.
    fn respond_static(&self, msg: &Value, p: &PermissionProfile) -> Option<Value> {
        if msg.get("type").and_then(Value::as_str) != Some("request") {
            return None;
        }
        match msg.get("kind").and_then(Value::as_str) {
            Some("permission") => Some(json!({
                "type": "answer",
                "id": msg.get("id"),
                "allow": matches!(p, PermissionProfile::Autonomous),
            })),
            Some("question") => None,
            _ => Some(json!({"type": "answer", "id": msg.get("id"), "error": "unknown request"})),
        }
    }
}
