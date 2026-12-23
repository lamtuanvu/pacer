#![allow(clippy::result_large_err)] // CoreError is the shared operation ABI.
use pacer_foundation::{
    Ctx,
    api::{CoreError, NativeOp, OpFuture},
};
use pacer_session_ops::{agents_ops, conversation};
use pacer_task_ops::{lifecycle_ops::project_api_task, session_context_ops};
use serde_json::{Value, json};

/// The task each session belongs to, as every other operation shows a task.
fn show_owners(ctx: &Ctx, reply: &mut Value) -> Result<(), CoreError> {
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home)
        .map_err(|e| CoreError::new(pacer_foundation::api::Code::Internal, e.to_string()))?;
    let rows = match reply {
        Value::Array(rows) => rows.as_mut_slice(),
        one => std::slice::from_mut(one),
    };
    for row in rows {
        let task = &row["ownerTask"];
        if task.is_object() {
            let live = task["activeAgentSessions"].clone();
            let mut shown = project_api_task(ctx, &mut store, task)?;
            if !live.is_null() {
                shown["activeAgentSessions"] = json!(live);
            }
            row["ownerTask"] = shown;
        }
    }
    Ok(())
}

macro_rules! agent_op {
    ($name:ident, $op:literal) => {
        fn $name(ctx: &Ctx, params: Value) -> OpFuture<'_> {
            Box::pin(async move {
                let mut reply = agents_ops::call(ctx, $op, &params).await?;
                show_owners(ctx, &mut reply)?;
                Ok(reply)
            })
        }
    };
}
agent_op!(agent_create, "session.agent.create");
agent_op!(agent_list, "session.agent.list");
agent_op!(agent_get, "session.agent.get");
agent_op!(agent_end, "session.agent.end");
agent_op!(agent_retry, "session.agent.retry");
agent_op!(agent_resume, "session.agent.resume");

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "session.context",
            call: session_context_ops::session_context,
        },
        NativeOp {
            name: "session.create",
            call: conversation::create,
        },
        NativeOp {
            name: "session.resume",
            call: conversation::resume,
        },
        NativeOp {
            name: "session.end",
            call: conversation::end,
        },
        NativeOp {
            name: "session.prepare",
            call: conversation::prepare,
        },
        NativeOp {
            name: "session.draft.create",
            call: conversation::draft_create,
        },
        NativeOp {
            name: "session.file.read",
            call: conversation::file_read,
        },
        NativeOp {
            name: "session.attachment.prepare",
            call: conversation::attachment_prepare,
        },
        NativeOp {
            name: "session.agent.create",
            call: agent_create,
        },
        NativeOp {
            name: "session.agent.list",
            call: agent_list,
        },
        NativeOp {
            name: "session.agent.get",
            call: agent_get,
        },
        NativeOp {
            name: "session.agent.end",
            call: agent_end,
        },
        NativeOp {
            name: "session.agent.retry",
            call: agent_retry,
        },
        NativeOp {
            name: "session.agent.resume",
            call: agent_resume,
        },
    ]
}
