//! The `test-seams` stand-in for the turn engine (S6.A3) so the acceptance suite can drive one turn's tools over
//! HTTP: `PACER_TEST_ASSISTANT_TURN={"turnId","conversationId","scope","maxRounds"}` opens that turn's tools at
//! start-up with the service's own reads and writes its `pag_` grant to `<PACER_HOME>/.test-assistant-grant`
//! (mode 0600). Creating `<PACER_HOME>/.test-assistant-turn-end` ends the turn, which revokes the grant, and
//! writes what the turn's calls collected to `<PACER_HOME>/.test-assistant-turn-cards.json`.
use super::core_child::CoreChild;
use crate::native::assistant_reads::ServeReads;
use pacer_assistant_ops::assistant_ops::{
    actions::StoreCards,
    tools::Scope,
    turn_tools::{self, TurnSpec},
};
use pacer_foundation::Ctx;
use pacer_status::compute::StatusRuntime;
use serde_json::{Value, json};
use std::{os::unix::fs::OpenOptionsExt, sync::Arc, time::Duration};

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let partial = path.with_extension("partial");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)?;
    file.write_all(text.as_bytes())?;
    std::fs::rename(&partial, path)
}

pub(super) fn start(ctx: &Ctx, core: Arc<CoreChild>, status: Arc<StatusRuntime>) {
    let Some(spec) = ctx
        .env
        .get("PACER_TEST_ASSISTANT_TURN")
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    else {
        return;
    };
    let ctx = ctx.at_now();
    tokio::spawn(async move {
        let text = |key: &str| spec[key].as_str().unwrap_or_default().to_owned();
        let turn = turn_tools::open(
            &ctx,
            TurnSpec {
                turn_id: text("turnId"),
                conversation_id: text("conversationId"),
                scope: Scope::from_value(&spec["scope"]),
                max_rounds: spec["maxRounds"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(8),
                deadline_at: ctx.now + 3600.0,
                grant: true,
                redactor: None,
            },
            Arc::new(ServeReads {
                core: Some(core),
                status,
            }),
            Arc::new(StoreCards),
        )
        .await;
        let turn = match turn {
            Ok(turn) => turn,
            Err(error) => {
                eprintln!("pacer: assistant seam: {}", error.message);
                return;
            }
        };
        let home = ctx.pacer_home.clone();
        if let Err(error) = write_private(
            &home.join(".test-assistant-grant"),
            turn.grant().unwrap_or_default(),
        ) {
            eprintln!("pacer: assistant seam: {error}");
            return;
        }
        while !home.join(".test-assistant-turn-end").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let state = turn.close();
        let report = json!({"cards": state.cards, "notes": state.notes, "used": state.used, "toolLog": state.tool_log});
        if let Err(error) = write_private(
            &home.join(".test-assistant-turn-cards.json"),
            &report.to_string(),
        ) {
            eprintln!("pacer: assistant seam: {error}");
        }
    });
}
